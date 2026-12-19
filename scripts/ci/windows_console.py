"""Native Windows pseudoconsole launch, terminal capture and cell sampling."""

import ctypes as C
import json
import os
import subprocess
import threading
import time
from ctypes import wintypes as W


class Coord(C.Structure):
    _fields_ = [("x", C.c_short), ("y", C.c_short)]


class Rect(C.Structure):
    _fields_ = [(name, C.c_short) for name in ("left", "top", "right", "bottom")]


class ScreenInfo(C.Structure):
    _fields_ = [
        ("size", Coord), ("cursor", Coord), ("attributes", W.WORD),
        ("window", Rect), ("maximum", Coord),
    ]


class Cell(C.Structure):
    _fields_ = [("char", W.WORD), ("attributes", W.WORD)]


class StartupInfo(C.Structure):
    _fields_ = [
        ("size", W.DWORD), ("reserved", W.LPWSTR), ("desktop", W.LPWSTR),
        ("title", W.LPWSTR),
        *((name, W.DWORD) for name in (
            "x", "y", "width", "height", "columns", "rows", "fill", "flags",
        )),
        ("show", W.WORD), ("reserved_size", W.WORD), ("reserved_bytes", C.c_void_p),
        ("stdin", W.HANDLE), ("stdout", W.HANDLE), ("stderr", W.HANDLE),
        ("attributes", C.c_void_p),
    ]


class ProcessInfo(C.Structure):
    _fields_ = [
        ("process", W.HANDLE), ("thread", W.HANDLE),
        ("pid", W.DWORD), ("tid", W.DWORD),
    ]


def api(name, result, *args):
    call = getattr(C.WinDLL("kernel32", use_last_error=True), name)
    call.restype = result
    call.argtypes = args
    return call


def require(success):
    if not success:
        raise C.WinError(C.get_last_error())


class Screen:
    def __init__(self, width, height):
        self.width = width
        self.height = height
        self.cells = (Cell * (width * height))()
        self.open = api(
            "CreateFileW", W.HANDLE, W.LPCWSTR, W.DWORD, W.DWORD,
            C.c_void_p, W.DWORD, W.DWORD, W.HANDLE,
        )
        self.info = api("GetConsoleScreenBufferInfo", W.BOOL, W.HANDLE, C.POINTER(ScreenInfo))
        self.read = api(
            "ReadConsoleOutputW", W.BOOL, W.HANDLE, C.POINTER(Cell),
            Coord, Coord, C.POINTER(Rect),
        )
        self.close = api("CloseHandle", W.BOOL, W.HANDLE)

    def sample(self):
        # CONOUT$ selects the active buffer, which can change on VT screen switches.
        output = self.open("CONOUT$", 0x80000000, 3, None, 3, 0, None)
        require(output != C.c_void_p(-1).value)
        try:
            info = ScreenInfo()
            require(self.info(output, C.byref(info)))
            window = info.window
            actual = (window.right - window.left + 1, window.bottom - window.top + 1)
            if actual != (self.width, self.height):
                raise RuntimeError(f"unexpected console viewport {actual}")
            require(self.read(
                output, self.cells, Coord(self.width, self.height), Coord(), C.byref(window),
            ))
            if window.right - window.left + 1 != self.width or window.bottom - window.top + 1 != self.height:
                raise RuntimeError("console viewport changed during ReadConsoleOutputW")
        finally:
            self.close(output)
        rows = []
        raw = bytes(self.cells)
        row_size = self.width * 4
        for start in range(0, len(raw), row_size):
            row = raw[start:start + row_size]
            text = bytes(value for index, value in enumerate(row) if index % 4 < 2)
            attributes = bytes(value for index, value in enumerate(row) if index % 4 >= 2)
            rows.append((text.decode("utf-16-le", errors="replace").rstrip("\0 "), attributes))
        return rows


def enable_vt_output(console):
    import msvcrt

    get_mode = api("GetConsoleMode", W.BOOL, W.HANDLE, C.POINTER(W.DWORD))
    set_mode = api("SetConsoleMode", W.BOOL, W.HANDLE, W.DWORD)
    handle = msvcrt.get_osfhandle(console.fileno())
    mode = W.DWORD()
    require(get_mode(handle, C.byref(mode)))
    require(set_mode(handle, mode.value | 0x0001 | 0x0004))



def run(command, width, height, output, drive):
    """Launch command in ConPTY while draining the native host's UTF-8/VT pipe."""
    import msvcrt

    pdword = C.POINTER(W.DWORD)
    phandle = C.POINTER(W.HANDLE)
    create_pipe = api("CreatePipe", W.BOOL, phandle, phandle, C.c_void_p, W.DWORD)
    create_console = api("CreatePseudoConsole", C.c_long, Coord, W.HANDLE, W.HANDLE, W.DWORD, phandle)
    close_console = api("ClosePseudoConsole", None, W.HANDLE)
    close = api("CloseHandle", W.BOOL, W.HANDLE)
    initialize = api(
        "InitializeProcThreadAttributeList", W.BOOL,
        C.c_void_p, W.DWORD, W.DWORD, C.POINTER(C.c_size_t),
    )
    update = api(
        "UpdateProcThreadAttribute", W.BOOL, C.c_void_p, W.DWORD,
        C.c_size_t, C.c_void_p, C.c_size_t, C.c_void_p, C.c_void_p,
    )
    delete = api("DeleteProcThreadAttributeList", None, C.c_void_p)
    create_process = api(
        "CreateProcessW", W.BOOL, W.LPCWSTR, W.LPWSTR, C.c_void_p,
        C.c_void_p, W.BOOL, W.DWORD, C.c_void_p, W.LPCWSTR,
        C.POINTER(StartupInfo), C.POINTER(ProcessInfo),
    )
    wait = api("WaitForSingleObject", W.DWORD, W.HANDLE, W.DWORD)
    terminate = api("TerminateProcess", W.BOOL, W.HANDLE, W.UINT)
    exit_code = api("GetExitCodeProcess", W.BOOL, W.HANDLE, pdword)

    input_read, input_write, output_read, output_write, console = (W.HANDLE() for _ in range(5))
    require(create_pipe(C.byref(input_read), C.byref(input_write), None, 0))
    require(create_pipe(C.byref(output_read), C.byref(output_write), None, 0))
    result = create_console(Coord(width, height), input_read, output_write, 0, C.byref(console))
    close(input_read)
    close(output_write)
    if result:
        raise RuntimeError(f"CreatePseudoConsole failed with HRESULT {result & 0xffffffff:#x}")
    input_fd = msvcrt.open_osfhandle(input_write.value, os.O_WRONLY | os.O_BINARY)
    output_fd = msvcrt.open_osfhandle(output_read.value, os.O_RDONLY | os.O_BINARY)
    errors = []

    def drain():
        try:
            with (output / "conpty.bin").open("wb") as capture, (output / "conpty-chunks.jsonl").open("w") as index:
                while chunk := os.read(output_fd, 65536):
                    index.write(json.dumps({
                        "ns": time.perf_counter_ns(), "offset": capture.tell(), "size": len(chunk),
                    }) + "\n")
                    capture.write(chunk)
        except OSError as error:
            errors.append(error)
        finally:
            os.close(output_fd)

    reader = threading.Thread(target=drain, daemon=True)
    reader.start()
    process = ProcessInfo()
    try:
        size = C.c_size_t()
        initialize(None, 1, 0, C.byref(size))
        attributes = C.create_string_buffer(size.value)
        require(initialize(attributes, 1, 0, C.byref(size)))
        try:
            # PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE takes the HPCON itself.
            require(update(attributes, 0, 0x00020016, console, C.sizeof(console), None, None))
            startup = StartupInfo(size=C.sizeof(StartupInfo), attributes=C.addressof(attributes))
            require(create_process(
                command[0], C.create_unicode_buffer(subprocess.list2cmdline(command)),
                None, None, False, 0x00080000, None, None, C.byref(startup), C.byref(process),
            ))
        finally:
            delete(attributes)
        close(process.thread)
        with os.fdopen(input_fd, "wb", buffering=0, closefd=False) as keys:
            drive(keys)
        if wait(process.process, 10000) != 0:
            raise RuntimeError("pseudoconsole child did not exit")
        code = W.DWORD()
        require(exit_code(process.process, C.byref(code)))
        if code.value:
            raise RuntimeError(f"pseudoconsole child exited with code {code.value}")
    finally:
        if process.process:
            if wait(process.process, 0) != 0:
                terminate(process.process, 1)
            close(process.process)
        os.close(input_fd)
        close_console(console)
        reader.join(timeout=10)
    if reader.is_alive() or errors:
        raise RuntimeError(f"ConPTY output did not drain cleanly: {errors}")
