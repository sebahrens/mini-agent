# Checking the slash picker on Windows

Run the manual **Windows slash picker release probe** in Actions to compare the
published x64 binaries for v1.12.2 and v1.12.3. This workflow is independent of
ordinary CI. It verifies the release checksums and the GitHub attestation for
each pinned tag and source commit before starting the app.

The probe uses a 100 × 32 Windows pseudoconsole. A local provider streams
24 transcript rows, pauses while the input holds `/mod`, then resumes.
After completion the probe checks ordinary text, `/`, `/mod`, `/model`,
Backspace and Escape. Each state has a stationary interval of at least ten
seconds.

Download the two workflow artifacts and compare `evidence/summary.json`.
A successful job means the sequence completed. Check the measurements to
determine whether the picker flickered. During `active-mod`, look for zero
`picker_changes` and `input_changes` while `prompt_changes` advances with the
spinner. The baseline intentionally exhibits the defect. Raw native console
samples are in `screen.jsonl`, with the terminal stream in `conpty.bin` and
timestamped offsets in `conpty-chunks.jsonl`. These samples cover console
cells and attributes. A Windows Terminal compositor or GPU issue requires
a separate desktop recording.

[Run 50438102014](https://github.com/sebahrens/mini-agent/actions/runs/50438102014)
recorded 68 active picker changes on v1.12.2 and zero on v1.12.3. Both builds
kept the idle picker steady.
