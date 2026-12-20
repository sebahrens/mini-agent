use crate::ui::input::{InputEditor, Picker};
use crate::ui::pickers::file::{FilePicker, walk_files, walk_files_streaming};
use crate::ui::pickers::list::ListPicker;
use crate::ui::pickers::models::ModelsPicker;
use std::path::PathBuf;

#[test]
fn test_command_picker_paste_keeps_query_and_buffer_coherent() {
    let mut input = InputEditor::new();
    input.buffer = "/".into();
    input.cursor = 1;
    input.start_command_picker();

    input.handle_paste("mod".to_string());

    assert_eq!(input.buffer, "/mod");
    assert_eq!(input.cursor, 4);
    let Some(Picker::Command(picker)) = input.picker.as_ref() else {
        panic!("command picker should remain active");
    };
    assert_eq!(picker.query, "mod");
    assert!(picker.matches().any(|m| m == "/model"));
}

#[test]
fn test_prefixed_picker_paste_keeps_unicode_query_and_cursor_coherent() {
    let mut input = InputEditor::new();
    input.set_prompt_names(vec!["café".to_string()]);
    input.buffer = "/prompt ".into();
    input.cursor = input.buffer.len();
    input.start_prompt_picker();

    input.handle_paste("café".to_string());

    assert_eq!(input.buffer, "/prompt café");
    assert_eq!(input.cursor, input.buffer.len());
    let Some(Picker::Prefixed(picker, "/prompt ")) = input.picker.as_ref() else {
        panic!("prompt picker should remain active");
    };
    assert_eq!(picker.query, "café");
    assert_eq!(picker.match_names(), vec!["café"]);
}

#[test]
fn test_multiline_paste_closes_picker_and_inserts_without_submitting() {
    let mut input = InputEditor::new();
    input.buffer = "/".into();
    input.cursor = 1;
    input.start_command_picker();

    input.handle_paste("mod\nnext".to_string());

    assert_eq!(input.buffer, "/mod\nnext");
    assert_eq!(input.cursor, input.buffer.len());
    assert!(input.picker.is_none());
}

#[test]
fn test_oversized_picker_paste_closes_picker_without_replaying_each_character() {
    let mut input = InputEditor::new();
    input.buffer = "/".into();
    input.cursor = 1;
    input.start_command_picker();
    let pasted = "x".repeat(257);

    input.handle_paste(pasted.clone());

    assert_eq!(input.buffer, format!("/{pasted}"));
    assert_eq!(input.cursor, input.buffer.len());
    assert!(input.picker.is_none());
}

#[test]
fn test_paste_without_picker_preserves_mid_buffer_behavior() {
    let mut input = InputEditor::new();
    input.load_text("ab");
    input.set_cursor(1);

    input.handle_paste("é\n".to_string());

    assert_eq!(input.buffer, "aé\nb");
    assert_eq!(input.cursor, "aé\n".len());
    assert!(input.picker.is_none());
}

#[test]
fn test_models_picker_starts_on_quick_group() {
    let mut picker = ModelsPicker::new();
    picker.set_groups(
        vec!["fast".to_string()],
        vec!["claude-opus-4-7".to_string()],
    );
    picker.activate();
    assert_eq!(picker.matches, vec!["fast".to_string()]);
}

#[test]
fn test_models_picker_tab_toggles_to_provider_group() {
    let mut picker = ModelsPicker::new();
    picker.set_groups(
        vec!["fast".to_string()],
        vec!["claude-opus-4-7".to_string()],
    );
    picker.activate();
    picker.toggle_group();
    assert_eq!(picker.matches, vec!["claude-opus-4-7".to_string()]);
}

#[test]
fn test_models_picker_starts_on_provider_when_quick_empty() {
    let mut picker = ModelsPicker::new();
    picker.set_groups(Vec::new(), vec!["claude-opus-4-7".to_string()]);
    picker.activate();
    assert_eq!(picker.matches, vec!["claude-opus-4-7".to_string()]);
}

#[test]
fn test_models_picker_fuzzy_subsequence_match() {
    let mut picker = ModelsPicker::new();
    picker.set_groups(
        Vec::new(),
        vec!["claude-opus-4-7".to_string(), "gpt-4o-mini".to_string()],
    );
    picker.activate();
    for c in "o47".chars() {
        picker.char_input(c);
    }
    assert_eq!(picker.selected_name(), Some("claude-opus-4-7"));
    assert!(!picker.matches.iter().any(|m| m == "gpt-4o-mini"));
}

#[test]
fn test_backspace_empty_query() {
    let mut picker = FilePicker::new();
    picker.test_set_cache(vec![PathBuf::from("test.rs")]);
    picker.backspace();
    assert!(picker.query.is_empty());
    assert_eq!(picker.cursor, 0);
}

#[test]
fn test_char_input_and_backspace_ascii() {
    let mut picker = FilePicker::new();
    picker.test_set_cache(vec![PathBuf::from("test.rs")]);
    picker.char_input('a');
    picker.char_input('b');
    picker.char_input('c');
    assert_eq!(picker.query, "abc");
    assert_eq!(picker.cursor, 3);

    picker.backspace();
    assert_eq!(picker.query, "ab");
    assert_eq!(picker.cursor, 2);

    picker.backspace();
    assert_eq!(picker.query, "a");
    assert_eq!(picker.cursor, 1);

    picker.backspace();
    assert_eq!(picker.query, "");
    assert_eq!(picker.cursor, 0);

    picker.backspace();
    assert_eq!(picker.query, "");
    assert_eq!(picker.cursor, 0);
}

#[test]
fn test_char_input_and_backspace_unicode() {
    let mut picker = FilePicker::new();
    picker.test_set_cache(vec![PathBuf::from("test.rs")]);

    picker.char_input('é');
    assert_eq!(picker.query, "é");
    assert_eq!(picker.cursor, 1);

    picker.char_input('ñ');
    assert_eq!(picker.query, "éñ");
    assert_eq!(picker.cursor, 2);

    picker.backspace();
    assert_eq!(picker.query, "é");
    assert_eq!(picker.cursor, 1);

    picker.backspace();
    assert_eq!(picker.query, "");
    assert_eq!(picker.cursor, 0);

    picker.char_input('a');
    picker.char_input('é');
    picker.char_input('b');
    assert_eq!(picker.query, "aéb");
    assert_eq!(picker.cursor, 3);

    picker.backspace();
    assert_eq!(picker.query, "aé");
    assert_eq!(picker.cursor, 2);

    picker.backspace();
    assert_eq!(picker.query, "a");
    assert_eq!(picker.cursor, 1);

    picker.backspace();
    assert_eq!(picker.query, "");
    assert_eq!(picker.cursor, 0);
}

#[test]
fn test_mid_query_insertion_unicode() {
    let mut picker = FilePicker::new();
    picker.test_set_cache(vec![PathBuf::from("test.rs")]);

    picker.char_input('a');
    picker.char_input('b');
    assert_eq!(picker.query, "ab");
    assert_eq!(picker.cursor, 2);

    picker.backspace();
    assert_eq!(picker.query, "a");
    assert_eq!(picker.cursor, 1);

    picker.char_input('é');
    assert_eq!(picker.query, "aé");
    assert_eq!(picker.cursor, 2);

    picker.char_input('c');
    assert_eq!(picker.query, "aéc");
    assert_eq!(picker.cursor, 3);

    picker.backspace();
    assert_eq!(picker.query, "aé");
    assert_eq!(picker.cursor, 2);

    picker.backspace();
    assert_eq!(picker.query, "a");
    assert_eq!(picker.cursor, 1);
}

#[test]
fn test_deactivate_and_reactivate() {
    let mut picker = FilePicker::new();
    picker.test_set_cache(vec![PathBuf::from("test.rs")]);
    picker.char_input('h');
    picker.char_input('i');
    assert_eq!(picker.query, "hi");

    picker.deactivate();
    assert!(!picker.active);

    picker.activate();
    assert!(picker.active);
    assert_eq!(picker.query, "");
    assert_eq!(picker.cursor, 0);
}

#[test]
fn test_backspace_cursor_never_negative() {
    let mut picker = FilePicker::new();
    picker.test_set_cache(vec![PathBuf::from("test.rs")]);
    for _ in 0..10 {
        picker.backspace();
    }
    assert_eq!(picker.cursor, 0);
    assert!(picker.query.is_empty());
}

#[test]
fn test_emoji_handling() {
    let mut picker = FilePicker::new();
    picker.test_set_cache(vec![PathBuf::from("test.rs")]);

    picker.char_input('🔥');
    assert_eq!(picker.query, "🔥");
    assert_eq!(picker.cursor, 1);

    picker.char_input('x');
    assert_eq!(picker.query, "🔥x");
    assert_eq!(picker.cursor, 2);

    picker.backspace();
    assert_eq!(picker.query, "🔥");
    assert_eq!(picker.cursor, 1);

    picker.backspace();
    assert_eq!(picker.query, "");
    assert_eq!(picker.cursor, 0);
}

// ── ListPicker tests ───────────────────────────────────────────────

#[test]
fn test_list_picker_filter() {
    let mut picker = ListPicker::new();
    picker.set_items(vec![
        "alpha".to_string(),
        "beta".to_string(),
        "gamma".to_string(),
    ]);
    picker.activate();
    assert_eq!(picker.len(), 3);

    picker.char_input('a');
    assert_eq!(picker.match_names(), vec!["alpha", "beta", "gamma"]);

    picker.char_input('l');
    assert_eq!(picker.match_names(), vec!["alpha"]);
}

#[test]
fn test_list_picker_navigation() {
    let mut picker = ListPicker::new();
    picker.set_items(vec!["a".to_string(), "b".to_string(), "c".to_string()]);
    picker.activate();
    assert_eq!(picker.selected, 0);

    picker.select_next();
    assert_eq!(picker.selected, 1);

    picker.select_prev();
    assert_eq!(picker.selected, 0);

    picker.select_prev();
    assert_eq!(picker.selected, 2);
}

#[test]
fn test_list_picker_backspace_and_char_unicode() {
    let mut picker = ListPicker::new();
    picker.set_items(vec!["test".to_string()]);

    picker.char_input('é');
    assert_eq!(picker.query, "é");
    assert_eq!(picker.cursor, 1);

    picker.char_input('ñ');
    assert_eq!(picker.query, "éñ");
    assert_eq!(picker.cursor, 2);

    picker.backspace();
    assert_eq!(picker.query, "é");
    assert_eq!(picker.cursor, 1);

    picker.backspace();
    assert_eq!(picker.query, "");
    assert_eq!(picker.cursor, 0);

    picker.backspace();
    assert_eq!(picker.query, "");
    assert_eq!(picker.cursor, 0);
}

#[test]
fn test_list_picker_reactivate_resets_state() {
    let mut picker = ListPicker::new();
    picker.set_items(vec!["a".to_string(), "b".to_string()]);
    picker.char_input('a');
    picker.char_input('b');
    assert_eq!(picker.query, "ab");

    picker.deactivate();
    assert!(!picker.active);

    picker.activate();
    assert!(picker.active);
    assert_eq!(picker.query, "");
    assert_eq!(picker.cursor, 0);
    assert_eq!(picker.selected, 0);
}

#[test]
fn test_static_commands_prepopulated() {
    let mut picker = ListPicker::with_static_commands();
    picker.activate();
    assert!(picker.len() > 5);

    picker.char_input('m');
    picker.char_input('o');
    picker.char_input('d');
    assert!(picker.matches().any(|m| m == "/model"));
}

// ── walk_files tests ────────────────────────────────────────────────

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn with_temp_dir<F>(f: F)
where
    F: FnOnce(&Path),
{
    let n = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("mini-agent_test_{}_{}", std::process::id(), n));
    fs::create_dir_all(&dir).unwrap();
    let canonical = dir.canonicalize().unwrap();
    f(&canonical);
    let _ = fs::remove_dir_all(&canonical);
}

#[test]
fn test_walk_files_includes_directories() {
    with_temp_dir(|root| {
        fs::create_dir(root.join("subdir")).unwrap();
        fs::write(root.join("file.txt"), b"hello").unwrap();

        let files = walk_files(&root.to_string_lossy());
        let names: Vec<&str> = files.iter().map(|p| p.to_str().unwrap()).collect();

        assert!(
            names.contains(&"file.txt"),
            "walk_files should include files"
        );
        assert!(
            names.contains(&"subdir"),
            "walk_files should include directories, got: {:?}",
            names
        );
    });
}

#[test]
fn test_walk_files_includes_nested_dirs() {
    with_temp_dir(|root| {
        fs::create_dir_all(root.join("a").join("b")).unwrap();
        fs::write(root.join("a").join("b").join("deep.txt"), b"deep").unwrap();

        let files = walk_files(&root.to_string_lossy());

        assert!(files.contains(&Path::new("a").to_path_buf()));
        assert!(files.contains(&Path::new("a").join("b")));
        assert!(files.contains(&Path::new("a").join("b").join("deep.txt")));
    });
}

#[test]
fn test_walk_files_lists_root_dotfiles_but_not_credentials() {
    with_temp_dir(|root| {
        fs::write(root.join(".env"), b"secret").unwrap();
        fs::write(root.join(".hidden"), b"listed at the root").unwrap();
        fs::create_dir(root.join("sub")).unwrap();
        fs::write(root.join("sub").join(".nested"), b"not listed").unwrap();
        fs::write(root.join("visible.txt"), b"hello").unwrap();

        let files = walk_files(&root.to_string_lossy());
        let names: Vec<&str> = files.iter().map(|p| p.to_str().unwrap()).collect();

        assert!(!names.contains(&".env"));
        assert!(names.contains(&".hidden"));
        assert!(!names.iter().any(|name| name.ends_with(".nested")));
        assert!(names.contains(&"visible.txt"));
    });
}

#[test]
fn test_walk_files_skips_files_in_dot_dirs() {
    with_temp_dir(|root| {
        fs::create_dir_all(root.join(".secret").join("nested")).unwrap();
        fs::write(
            root.join(".secret").join("nested").join("file.txt"),
            b"hidden",
        )
        .unwrap();
        fs::write(root.join(".secret").join("secret_file.txt"), b"hidden").unwrap();
        fs::write(root.join("public.txt"), b"visible").unwrap();

        let files = walk_files(&root.to_string_lossy());
        let names: Vec<&str> = files.iter().map(|p| p.to_str().unwrap()).collect();

        assert!(!names.contains(&".secret"));
        assert!(!names.contains(&".secret/nested"));
        assert!(!names.contains(&".secret/nested/file.txt"));
        assert!(!names.contains(&".secret/secret_file.txt"));
        assert!(names.contains(&"public.txt"));
    });
}

#[test]
fn test_walk_files_root_is_sorted_and_stripped() {
    with_temp_dir(|root| {
        fs::write(root.join("z.txt"), b"z").unwrap();
        fs::write(root.join("c.txt"), b"c").unwrap();
        fs::write(root.join("a.txt"), b"a").unwrap();

        let files = walk_files(&root.to_string_lossy());
        let names: Vec<&str> = files.iter().map(|p| p.to_str().unwrap()).collect();

        assert!(
            !names.contains(&""),
            "the walk root must not be listed as an empty path, got {names:?}"
        );

        let file_indices: Vec<usize> = names
            .iter()
            .enumerate()
            .filter(|(_, n)| n.ends_with(".txt"))
            .map(|(i, _)| i)
            .collect();
        assert!(
            file_indices.windows(2).all(|w| w[0] < w[1]),
            "files should be sorted"
        );
    });
}

#[test]
fn test_walk_files_empty_directory() {
    with_temp_dir(|root| {
        let files = walk_files(&root.to_string_lossy());
        let names: Vec<&str> = files.iter().map(|p| p.to_str().unwrap()).collect();

        assert!(names.is_empty(), "empty dir lists nothing, got {names:?}");
    });
}

#[test]
fn test_walk_files_finds_a_file_sorted_after_hundreds_of_entries() {
    // Regression for mini-agent-2lt0a: the old walk stopped after 200 paths
    // (directories included), so anything sorting after a busy folder, such
    // as `src/` in this repository, was never offered.
    with_temp_dir(|root| {
        for i in 0..150 {
            fs::create_dir_all(root.join("aaa_dirs").join(format!("d{i:03}"))).unwrap();
        }
        fs::create_dir(root.join("bbb_files")).unwrap();
        for i in 0..250 {
            fs::write(root.join("bbb_files").join(format!("f{i:03}.txt")), b"x").unwrap();
        }
        fs::create_dir(root.join("zzz")).unwrap();
        fs::write(root.join("zzz").join("target.rs"), b"fn main() {}").unwrap();

        let files = walk_files(&root.to_string_lossy());

        assert!(files.len() > 400, "walked {} entries", files.len());
        assert!(
            files.contains(&Path::new("zzz").join("target.rs")),
            "a file sorted after 400 entries must still be found"
        );
    });
}

#[test]
fn test_walk_files_respects_gitignore_and_prunes_dot_git() {
    with_temp_dir(|root| {
        fs::create_dir_all(root.join(".git").join("objects")).unwrap();
        fs::write(root.join(".git").join("objects").join("abc"), b"blob").unwrap();
        fs::write(root.join(".gitignore"), b"ignored/\n*.log\n").unwrap();
        fs::create_dir(root.join("ignored")).unwrap();
        fs::write(root.join("ignored").join("x.rs"), b"x").unwrap();
        fs::write(root.join("debug.log"), b"log").unwrap();
        fs::write(root.join("kept.rs"), b"kept").unwrap();

        let files = walk_files(&root.to_string_lossy());
        let names: Vec<String> = files
            .iter()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .collect();

        assert!(names.contains(&"kept.rs".to_string()), "got {names:?}");
        assert!(
            names.iter().all(|n| n != ".git" && !n.starts_with(".git/")),
            "nothing under .git may be listed: {names:?}"
        );
        assert!(
            names.iter().all(|n| !n.starts_with("ignored")),
            "gitignored directories must be skipped: {names:?}"
        );
        assert!(!names.contains(&"debug.log".to_string()), "got {names:?}");
    });
}

#[test]
fn test_file_picker_empty_query_never_highlights_an_empty_path() {
    // mini-agent-fis1t: Enter/Tab right after `@` used to insert the empty
    // root entry and so delete the `@`.
    with_temp_dir(|root| {
        fs::write(root.join("a.txt"), b"a").unwrap();
        let mut picker = FilePicker::new();
        picker.test_set_cache(walk_files(&root.to_string_lossy()));
        picker.char_input('a');
        picker.backspace();
        let selected = picker.selected_path().expect("a.txt is listed");
        assert_eq!(selected, &PathBuf::from("a.txt"));
    });
}

#[test]
fn test_file_picker_is_not_loading_once_the_cache_is_set() {
    let mut picker = FilePicker::new();
    picker.test_set_cache(vec![PathBuf::from("a.txt")]);
    assert!(!picker.is_loading());
    let mut wrapped = Picker::File(picker);
    assert!(!wrapped.is_loading());
    assert!(
        !wrapped.poll_background(),
        "nothing to repaint without a background walk"
    );
}

// ── walk_files_streaming tests ───────────────────────────────────────

#[test]
fn test_walk_files_streaming_batches_match_walk_files() {
    with_temp_dir(|root| {
        for i in 0..30 {
            fs::write(root.join(format!("file{:02}.txt", i)), b"x").unwrap();
        }

        let mut batches: Vec<Vec<std::path::PathBuf>> = Vec::new();
        walk_files_streaming(
            &root.to_string_lossy(),
            &std::sync::atomic::AtomicBool::new(false),
            |batch| {
                batches.push(batch);
                true
            },
        );

        assert!(
            batches.len() > 1,
            "30 entries should arrive in multiple batches"
        );
        assert!(batches.iter().all(|b| b.len() <= 25));

        let streamed: Vec<&std::path::PathBuf> = batches.iter().flatten().collect();
        let full = walk_files(&root.to_string_lossy());
        assert_eq!(
            streamed,
            full.iter().collect::<Vec<_>>(),
            "streamed batches should equal the full walk, in order"
        );
    });
}

#[test]
fn test_walk_files_streaming_cancel_stops_immediately() {
    with_temp_dir(|root| {
        for i in 0..10 {
            fs::write(root.join(format!("file{}.txt", i)), b"x").unwrap();
        }

        let cancel = std::sync::atomic::AtomicBool::new(true);
        let mut files = Vec::new();
        walk_files_streaming(&root.to_string_lossy(), &cancel, |batch| {
            files.extend(batch);
            true
        });
        assert!(
            files.is_empty(),
            "a pre-set cancel flag should prevent any results"
        );
    });
}

#[test]
fn test_walk_files_streaming_emit_false_stops_early() {
    with_temp_dir(|root| {
        for i in 0..60 {
            fs::write(root.join(format!("file{:02}.txt", i)), b"x").unwrap();
        }

        let mut files = Vec::new();
        walk_files_streaming(
            &root.to_string_lossy(),
            &std::sync::atomic::AtomicBool::new(false),
            |batch| {
                files.extend(batch);
                false // refuse every batch: stop after the first one
            },
        );
        assert!(
            files.len() <= 25,
            "refusing the first batch should stop the walk, got {} files",
            files.len()
        );
    });
}

// --- byte-offset regressions: `rfind('@')` returns a byte index ---

mod file_picker_multibyte {
    use super::*;
    use crate::ui::pickers::handlers::handle_file_key;
    use compact_str::CompactString;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::empty())
    }

    /// Buffer "日本語 @" + typed query, picker active with a fixed cache.
    fn picker_after_at(prefix: &str, query: &str) -> (CompactString, usize, FilePicker) {
        let mut picker = FilePicker::new();
        picker.test_set_cache(vec![
            PathBuf::from("src/main.rs"),
            PathBuf::from("README.md"),
        ]);
        let mut buffer: CompactString = format!("{prefix}@").into();
        let mut cursor = buffer.len();
        for c in query.chars() {
            assert!(handle_file_key(
                &mut buffer,
                &mut cursor,
                &mut picker,
                key(KeyCode::Char(c))
            ));
        }
        (buffer, cursor, picker)
    }

    #[test]
    fn file_picker_char_input_after_cjk_prefix_keeps_bytes_coherent() {
        let (buffer, cursor, picker) = picker_after_at("日本語 ", "ma");
        assert_eq!(buffer, "日本語 @ma");
        assert_eq!(cursor, buffer.len());
        assert_eq!(picker.query, "ma");
    }

    #[test]
    fn file_picker_backspace_on_empty_query_removes_only_the_at_after_cjk() {
        let (mut buffer, mut cursor, mut picker) = picker_after_at("日本語 ", "");
        assert!(handle_file_key(
            &mut buffer,
            &mut cursor,
            &mut picker,
            key(KeyCode::Backspace)
        ));
        // Char-based slicing with the byte index of '@' (10) kept 10 *chars*,
        // i.e. the '@' survived and text was duplicated.
        assert_eq!(buffer, "日本語 ");
        assert_eq!(cursor, buffer.len());
        assert!(buffer.is_char_boundary(cursor));
    }

    #[test]
    fn file_picker_ctrl_h_on_empty_query_removes_only_the_at_after_emoji() {
        let (mut buffer, mut cursor, mut picker) = picker_after_at("🦀 ", "");
        let ctrl_h = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL);
        assert!(handle_file_key(
            &mut buffer,
            &mut cursor,
            &mut picker,
            ctrl_h
        ));
        assert_eq!(buffer, "🦀 ");
        assert_eq!(cursor, buffer.len());
    }

    #[test]
    fn file_picker_esc_drops_at_and_query_after_cjk() {
        let (mut buffer, mut cursor, mut picker) = picker_after_at("日本語 ", "ma");
        assert!(handle_file_key(
            &mut buffer,
            &mut cursor,
            &mut picker,
            key(KeyCode::Esc)
        ));
        assert_eq!(buffer, "日本語 ");
        assert_eq!(cursor, buffer.len());
    }

    #[test]
    fn file_picker_esc_with_multibyte_query_and_tail() {
        let mut picker = FilePicker::new();
        picker.test_set_cache(vec![PathBuf::from("café.rs")]);
        let mut buffer: CompactString = "é @ tail".into();
        let mut cursor = "é @".len();
        for c in "caf".chars() {
            handle_file_key(&mut buffer, &mut cursor, &mut picker, key(KeyCode::Char(c)));
        }
        assert_eq!(buffer, "é @caf tail");
        handle_file_key(&mut buffer, &mut cursor, &mut picker, key(KeyCode::Esc));
        assert_eq!(buffer, "é  tail");
        assert_eq!(cursor, "é ".len());
    }

    #[test]
    fn file_picker_enter_inserts_path_after_cjk_prefix() {
        let (mut buffer, mut cursor, mut picker) = picker_after_at("日本語 ", "main");
        assert_eq!(picker.selected_path(), Some(&PathBuf::from("src/main.rs")));
        assert!(handle_file_key(
            &mut buffer,
            &mut cursor,
            &mut picker,
            key(KeyCode::Enter)
        ));
        assert_eq!(buffer, "日本語 src/main.rs");
        assert_eq!(cursor, buffer.len());
    }

    #[test]
    fn file_picker_enter_keeps_multibyte_tail_after_query() {
        let mut picker = FilePicker::new();
        picker.test_set_cache(vec![PathBuf::from("README.md")]);
        let mut buffer: CompactString = "🦀 @ 日本".into();
        let mut cursor = "🦀 @".len();
        for c in "read".chars() {
            handle_file_key(&mut buffer, &mut cursor, &mut picker, key(KeyCode::Char(c)));
        }
        assert_eq!(buffer, "🦀 @read 日本");
        handle_file_key(&mut buffer, &mut cursor, &mut picker, key(KeyCode::Enter));
        assert_eq!(buffer, "🦀 README.md 日本");
        assert_eq!(cursor, "🦀 README.md".len());
    }
}

// --- slash picker interaction contract ---

mod slash_picker_contract {
    use super::*;
    use crate::ui::pickers::handlers::{
        CommandPickerCtx, handle_command_key, handle_file_key, handle_models_key,
        handle_prefixed_key,
    };
    use crate::ui::pickers::list::{available_commands, match_rank};
    use crate::ui::pickers::{PickerWindow, picker_window};
    use compact_str::CompactString;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    /// Route a key the way `App::handle_key_event` does: an active picker sees
    /// it first, and a key the picker does not consume reaches the editor.
    fn press(
        input: &mut InputEditor,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Option<CompactString> {
        let key = KeyEvent::new(code, modifiers);
        if input.picker.as_ref().is_some_and(Picker::active) && input.handle_picker_key(key) {
            return None;
        }
        input.handle_key(key)
    }

    fn typed(input: &mut InputEditor, text: &str) {
        for c in text.chars() {
            assert_eq!(press(input, KeyCode::Char(c), KeyModifiers::NONE), None);
        }
    }

    fn command_picker_open(input: &InputEditor) -> bool {
        matches!(input.picker.as_ref(), Some(Picker::Command(p)) if p.active)
    }

    fn highlighted(input: &InputEditor) -> Option<String> {
        match input.picker.as_ref() {
            Some(Picker::Command(p)) if p.active => p.selected_name().map(str::to_string),
            _ => None,
        }
    }

    #[test]
    fn backspace_on_the_bare_slash_removes_it_and_a_new_slash_reopens_completion() {
        for (code, modifiers) in [
            (KeyCode::Backspace, KeyModifiers::NONE),
            (KeyCode::Char('h'), KeyModifiers::CONTROL),
        ] {
            let mut input = InputEditor::new();
            typed(&mut input, "/");
            assert!(command_picker_open(&input));

            assert_eq!(press(&mut input, code, modifiers), None);
            assert_eq!(input.buffer, "");
            assert_eq!(input.cursor, 0);
            assert!(!command_picker_open(&input));

            typed(&mut input, "/mo");
            assert!(
                command_picker_open(&input),
                "a new slash must reopen completion"
            );
            assert_eq!(input.buffer, "/mo");
        }
    }

    /// mini-agent-5eoy7.2: the highlighted `@agent:<name>` row keeps its
    /// `@` and ends with a space so the prompt text can follow.
    #[cfg(feature = "subagents")]
    #[test]
    fn tab_inserts_the_highlighted_agent_mention_keeping_the_at_and_a_space() {
        for code in [KeyCode::Tab, KeyCode::Enter] {
            let mut input = InputEditor::new();
            input.set_agent_mentions(described(&["general", "review"]));
            typed(&mut input, "ask @");
            let Some(Picker::File(picker)) = input.picker.as_mut() else {
                panic!("@ after a space opens the file picker");
            };
            picker.test_set_cache(vec![PathBuf::from("review-notes.md")]);
            typed(&mut input, "rev");
            let Some(Picker::File(picker)) = input.picker.as_ref() else {
                panic!("the file picker stays open while typing");
            };
            assert_eq!(
                picker.selected_path(),
                Some(&PathBuf::from("@agent:review"))
            );
            assert_eq!(press(&mut input, code, KeyModifiers::NONE), None);
            assert_eq!(input.buffer, "ask @agent:review ", "{code:?}");
            assert_eq!(input.cursor, input.buffer.len());
            assert!(!input.picker.as_ref().is_some_and(Picker::active));
        }
    }

    /// mini-agent-5eoy7.2: persona rows fill the first window for an empty
    /// or short query, ahead of MCP operands and walked files.
    #[cfg(feature = "subagents")]
    #[test]
    fn agent_rows_precede_file_rows_for_an_empty_query() {
        let mut input = InputEditor::new();
        input.set_agent_mentions(described(&["general", "review"]));
        #[cfg(feature = "mcp")]
        input.set_mcp_resources(vec!["mcp:srv:notes".into()]);
        typed(&mut input, "@");
        let Some(Picker::File(picker)) = input.picker.as_mut() else {
            panic!("@ opens the file picker");
        };
        picker.test_set_cache(vec![PathBuf::from("a.txt"), PathBuf::from("agent.md")]);
        typed(&mut input, "a");
        press(&mut input, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(input.buffer, "@");
        let Some(Picker::File(picker)) = input.picker.as_ref() else {
            panic!("backspacing the query keeps the picker open");
        };
        let mut expected = vec![
            PathBuf::from("@agent:general"),
            PathBuf::from("@agent:review"),
        ];
        #[cfg(feature = "mcp")]
        expected.push(PathBuf::from("@mcp:srv:notes"));
        expected.extend([PathBuf::from("a.txt"), PathBuf::from("agent.md")]);
        assert_eq!(picker.matches, expected);
        assert_eq!(picker.selected_path(), Some(&expected[0]));
        let mut bytes = Vec::new();
        picker.draw(&mut bytes, 80, 20).unwrap();
        let rendered = String::from_utf8(bytes).unwrap();
        assert!(rendered.contains("@agent:general"), "{rendered:?}");
    }

    /// mini-agent-5eoy7.2: the `@agent:` rows and the `/agent` sub-picker
    /// read one trusted persona source: an untrusted project persona is
    /// absent from both, and both pick it up after a refresh once trusted.
    #[cfg(feature = "subagents")]
    #[test]
    fn agent_rows_follow_the_trusted_persona_source() {
        let fixture = crate::tests::OwnedTestDirectory::new("agent-mention-trust");
        let root = fixture.path();
        let paths = crate::paths::AppPaths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            local_data_dir: root.join("local"),
            state_dir: root.join("state"),
            cache_dir: root.join("cache"),
            credentials_dir: root.join("credentials"),
            project_dir: Some(root.join(".mini-agent")),
        };
        crate::paths::prepare_storage_roots(&paths).unwrap();
        std::fs::create_dir_all(root.join(".mini-agent/agents")).unwrap();
        std::fs::write(
            root.join(".mini-agent/agents/projectonly.md"),
            "project persona",
        )
        .unwrap();
        let workspace = crate::paths::WorkspaceBinding::capture(root).unwrap();

        // What App::refresh_custom_commands does on `@` and `/`.
        let refresh = |input: &mut InputEditor| {
            let entries = crate::context::agents::available_described_names_for_paths_and_workspace(
                &paths, &workspace,
            );
            let names: Vec<String> = entries.iter().map(|(name, _)| name.clone()).collect();
            assert_eq!(
                names,
                crate::context::agents::available_names_for_paths_and_workspace(&paths, &workspace),
                "names and descriptions come from the one trusted source"
            );
            input.set_agent_names(names);
            input.set_agent_mentions(entries);
        };
        let rows = |input: &mut InputEditor| -> (Vec<String>, Vec<String>) {
            typed(input, "@");
            let Some(Picker::File(picker)) = input.picker.as_mut() else {
                panic!("@ opens the file picker");
            };
            picker.test_set_cache(Vec::new());
            let mentions = picker
                .matches
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .filter(|row| row.starts_with("@agent:"))
                .collect();
            press(input, KeyCode::Esc, KeyModifiers::NONE);
            assert_eq!(input.buffer, "");
            typed(input, "/agent");
            press(input, KeyCode::Tab, KeyModifiers::NONE);
            let Some(Picker::Prefixed(picker, "/agent ")) = input.picker.as_ref() else {
                panic!("/agent opens its persona picker");
            };
            let names = picker.matches().map(str::to_string).collect::<Vec<_>>();
            input.load_text("");
            input.picker = None;
            (mentions, names)
        };

        let mut input = InputEditor::new();
        refresh(&mut input);
        let (mentions, names) = rows(&mut input);
        assert!(!names.is_empty(), "compiled-in personas are listed");
        assert!(!names.iter().any(|name| name == "projectonly"));
        assert_eq!(
            mentions,
            names
                .iter()
                // `/agent default` clears the persona; it is no persona to mention.
                .filter(|name| name.as_str() != "default")
                .map(|name| format!("@agent:{name}"))
                .collect::<Vec<_>>()
        );

        let config = paths.project_config_file().unwrap();
        std::fs::write(&config, "default_prompt = \"code\"\n").unwrap();
        crate::config::load::trust_project_config(&config, &paths.project_config_trust_file())
            .unwrap();
        refresh(&mut input);
        let (mentions, names) = rows(&mut input);
        assert!(names.iter().any(|name| name == "projectonly"));
        assert!(mentions.iter().any(|row| row == "@agent:projectonly"));
        typed(&mut input, "@projectonly");
        let Some(Picker::File(picker)) = input.picker.as_mut() else {
            panic!("@ opens the file picker");
        };
        picker.test_set_cache(Vec::new());
        let mut bytes = Vec::new();
        picker.draw(&mut bytes, 80, 20).unwrap();
        let rendered = String::from_utf8(bytes).unwrap();
        assert!(
            rendered.contains("@agent:projectonly") && rendered.contains("project persona"),
            "{rendered:?}"
        );
        drop(workspace);
    }

    #[cfg(feature = "subagents")]
    fn described(names: &[&str]) -> Vec<(String, String)> {
        names
            .iter()
            .map(|name| (name.to_string(), format!("{name} persona")))
            .collect()
    }

    /// The visible text of each drawn overlay row: escape sequences are
    /// stripped and every cursor move (`CSI ... H`) starts a new row.
    #[cfg(feature = "subagents")]
    fn visible_rows(rendered: &str) -> Vec<String> {
        let mut rows = vec![String::new()];
        let mut chars = rendered.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' {
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for c in chars.by_ref() {
                        if c.is_ascii_alphabetic() {
                            if c == 'H' {
                                rows.push(String::new());
                            }
                            break;
                        }
                    }
                }
                continue;
            }
            rows.last_mut().unwrap().push(c);
        }
        rows.retain(|row| !row.is_empty());
        rows
    }

    /// mini-agent-5eoy7.5: a persona row draws `@agent:<name>  <description>`
    /// with the description dimmed and cut to the row width; file rows have
    /// no detail column, and the description is never matched.
    #[cfg(feature = "subagents")]
    #[test]
    fn agent_rows_label_write_personas_and_the_agent_picker_names_the_main_agent() {
        let mut input = InputEditor::new();
        input.set_agent_mentions(vec![
            ("editor".into(), "Edits files".into()),
            ("review".into(), "Reviews".into()),
        ]);
        input.set_agent_write_names(vec!["editor".into()]);
        typed(&mut input, "@");
        let Some(Picker::File(picker)) = input.picker.as_ref() else {
            panic!("@ opens the file picker");
        };
        let mut bytes = Vec::new();
        picker.draw(&mut bytes, 100, 20).unwrap();
        let rows = visible_rows(&String::from_utf8(bytes).unwrap());
        assert!(
            rows[0].contains("[write-capable sub-agent] Edits files"),
            "{rows:?}"
        );
        assert!(
            rows[1].contains("[read-only sub-agent] Reviews"),
            "{rows:?}"
        );

        let mut input = InputEditor::new();
        let names = crate::context::agents::main_picker_names(&[("review".into(), String::new())]);
        assert_eq!(names, ["herdr", "review"]);
        input.set_agent_names(names);
        typed(&mut input, "/agent ");
        let Some(Picker::Prefixed(list, _)) = input.picker.as_ref() else {
            panic!("/agent opens a sub-picker");
        };
        assert!(list.display_rows()[0].contains("main-agent persona"));
    }

    #[cfg(feature = "subagents")]
    #[test]
    fn agent_rows_draw_a_dimmed_truncated_description_that_is_never_matched() {
        let mut input = InputEditor::new();
        input.set_agent_mentions(vec![(
            "review".into(),
            "Careful code reviewer for subtle regressions".into(),
        )]);
        typed(&mut input, "@");
        let Some(Picker::File(picker)) = input.picker.as_mut() else {
            panic!("@ opens the file picker");
        };
        picker.test_set_cache(vec![PathBuf::from("notes.md")]);
        typed(&mut input, "e");
        let Some(Picker::File(picker)) = input.picker.as_ref() else {
            panic!("the file picker stays open while typing");
        };
        assert_eq!(
            picker.matches,
            vec![PathBuf::from("@agent:review"), PathBuf::from("notes.md")]
        );

        let mut bytes = Vec::new();
        picker.draw(&mut bytes, 80, 20).unwrap();
        let rendered = String::from_utf8(bytes).unwrap();
        let dim = format!(
            "{}",
            crossterm::style::SetAttribute(crossterm::style::Attribute::Dim)
        );
        assert_eq!(
            rendered.matches(dim.as_str()).count(),
            1,
            "only the persona row has a detail"
        );
        assert_eq!(
            visible_rows(&rendered),
            vec![
                "▸ @agent:review  [read-only sub-agent] Careful code reviewer for subtle regress",
                "  notes.md",
            ]
        );

        // At 30 columns the row keeps the marker, the name and as much of
        // the description as fits (30 - 3 - 13 - 2 = 12 cells), on one line.
        let mut bytes = Vec::new();
        picker.draw(&mut bytes, 30, 20).unwrap();
        assert_eq!(
            visible_rows(&String::from_utf8(bytes).unwrap()),
            vec!["▸ @agent:review  [read-only s", "  notes.md"]
        );

        // Too narrow for any description: the name alone is drawn.
        let mut bytes = Vec::new();
        picker.draw(&mut bytes, 17, 20).unwrap();
        assert_eq!(
            visible_rows(&String::from_utf8(bytes).unwrap()),
            vec!["▸ @agent:review", "  notes.md"]
        );

        // A word only present in the description matches nothing.
        let mut input = InputEditor::new();
        input.set_agent_mentions(vec![(
            "review".into(),
            "Careful code reviewer for subtle regressions".into(),
        )]);
        typed(&mut input, "@");
        let Some(Picker::File(picker)) = input.picker.as_mut() else {
            panic!("@ opens the file picker");
        };
        picker.test_set_cache(Vec::new());
        typed(&mut input, "subtle");
        let Some(Picker::File(picker)) = input.picker.as_ref() else {
            panic!("the file picker stays open while typing");
        };
        assert!(picker.matches.is_empty(), "{:?}", picker.matches);
    }

    /// mini-agent-o6zkz: backing out of an argument picker returns to slash
    /// completion for the command instead of leaving a dead `/command `.
    #[test]
    fn backspace_out_of_an_argument_picker_reopens_command_completion() {
        let mut input = InputEditor::new();
        input.set_theme_names(vec!["dark".to_string(), "light".to_string()]);
        typed(&mut input, "/theme");
        press(&mut input, KeyCode::Enter, KeyModifiers::NONE);
        assert!(matches!(input.picker.as_ref(), Some(Picker::Prefixed(p, "/theme ")) if p.active));
        typed(&mut input, "d");
        press(&mut input, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(input.buffer, "/theme ");

        press(&mut input, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(input.buffer, "/theme");
        assert_eq!(input.cursor, input.buffer.len());
        assert!(command_picker_open(&input));
        assert_eq!(highlighted(&input).as_deref(), Some("/theme"));

        // Further Backspaces edit the command query, down to the bare slash.
        for _ in 0.."theme".len() {
            press(&mut input, KeyCode::Backspace, KeyModifiers::NONE);
        }
        assert_eq!(input.buffer, "/");
        assert!(command_picker_open(&input));
        press(&mut input, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(input.buffer, "");
        assert!(!command_picker_open(&input));
    }

    /// mini-agent-9rbwc: `/model` is the selector: its picker groups quick
    /// aliases and provider models, marks the current model, and inserts
    /// the choice as `/model <name>`.
    #[test]
    fn model_opens_the_grouped_model_picker_with_the_current_model() {
        let mut input = InputEditor::new();
        input.set_quick_model_names(vec!["fast".to_string(), "smart".to_string()]);
        input.set_live_model_names(vec!["org/a".to_string(), "org/b".to_string()]);
        input.set_current_model(Some("smart".to_string()));
        typed(&mut input, "/model");
        assert_eq!(press(&mut input, KeyCode::Enter, KeyModifiers::NONE), None);
        assert_eq!(input.buffer, "/model ");
        let Some(Picker::Models(picker)) = input.picker.as_ref() else {
            panic!("/model opens the model picker");
        };
        assert_eq!(picker.prefix, "/model ");
        assert_eq!(picker.selected_name(), Some("smart"));
        assert!(
            picker
                .display_rows()
                .contains(&"smart  (current)".to_string())
        );

        press(&mut input, KeyCode::Tab, KeyModifiers::NONE);
        typed(&mut input, "b");
        assert_eq!(input.buffer, "/model b");
        assert_eq!(press(&mut input, KeyCode::Enter, KeyModifiers::NONE), None);
        assert_eq!(input.buffer, "/model org/b");
        assert_eq!(
            press(&mut input, KeyCode::Enter, KeyModifiers::NONE).as_deref(),
            Some("/model org/b")
        );

        // Typing the argument after a closed picker opens the same picker.
        input.load_text("/model ");
        typed(&mut input, "f");
        assert!(matches!(
            input.picker.as_ref(),
            Some(Picker::Models(p)) if p.active && p.prefix == "/model " && p.query == "f"
        ));
    }

    #[test]
    fn fully_typed_arguments_submit_without_a_second_enter() {
        for command in [
            "/model org/a",
            "/models fast",
            "/models refresh",
            "/model raw/new-model",
            "/prompt café",
            "/prompt missing",
            "/theme dark",
            "/provider local",
            "/provider unavailable",
            "/queue clear",
        ] {
            let mut input = InputEditor::new();
            input.set_quick_model_names(vec!["fast".into()]);
            input.set_live_model_names(vec!["org/a".into()]);
            input.set_prompt_names(vec!["café".into()]);
            input.set_theme_names(vec!["dark".into()]);
            input.set_provider_names(vec!["local".into()]);
            typed(&mut input, command);
            assert!(
                input.picker.as_ref().is_some_and(Picker::active),
                "{command}"
            );
            assert_eq!(
                press(&mut input, KeyCode::Enter, KeyModifiers::NONE).as_deref(),
                Some(command),
                "{command}"
            );
            assert!(input.buffer.is_empty(), "{command}");
            assert!(
                !input.picker.as_ref().is_some_and(Picker::active),
                "{command}"
            );
        }
    }

    /// mini-agent-sskdu.46: Tab after the canonical name lists the quick models.
    #[test]
    fn subagent_models_tab_completion_lists_quick_models_for_both_spellings() {
        for command in ["/subagent-models ", "/models-subagent "] {
            let mut input = InputEditor::new();
            input.set_quick_model_names(vec!["fast".into(), "smart".into()]);
            input.load_text(command);
            press(&mut input, KeyCode::Tab, KeyModifiers::NONE);
            assert!(
                input.picker.as_ref().is_some_and(Picker::active),
                "{command}"
            );
        }
    }

    #[test]
    fn argument_tab_completion_still_waits_for_enter_to_submit() {
        let mut input = InputEditor::new();
        input.set_prompt_names(vec!["café".into()]);
        typed(&mut input, "/prompt caf");
        assert_eq!(press(&mut input, KeyCode::Tab, KeyModifiers::NONE), None);
        assert_eq!(input.buffer, "/prompt café");
        assert_eq!(
            press(&mut input, KeyCode::Enter, KeyModifiers::NONE).as_deref(),
            Some("/prompt café")
        );
    }

    /// mini-agent-lqq0c: aliases are not suggested but still run in one Enter.
    #[test]
    fn hidden_aliases_are_not_suggested_but_run_when_typed_in_full() {
        let mut input = InputEditor::new();
        typed(&mut input, "/comp");
        let Some(Picker::Command(picker)) = input.picker.as_ref() else {
            panic!("command picker open");
        };
        assert_eq!(picker.match_names(), ["/compress"]);
        for alias in ["/exit", "/compact", "/thinking", "/tutorial"] {
            let mut input = InputEditor::new();
            typed(&mut input, alias);
            assert_eq!(
                press(&mut input, KeyCode::Enter, KeyModifiers::NONE).as_deref(),
                Some(alias)
            );
        }
    }

    #[test]
    fn backspace_after_an_inserted_command_reopens_completion() {
        let mut input = InputEditor::new();
        typed(&mut input, "/hel");
        press(&mut input, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(input.buffer, "/help ");
        assert!(!command_picker_open(&input));
        press(&mut input, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(input.buffer, "/help");
        assert!(command_picker_open(&input));
        assert_eq!(highlighted(&input).as_deref(), Some("/help"));
        // Plain prose with a space never reopens it.
        let mut input = InputEditor::new();
        input.load_text("/help me x");
        press(&mut input, KeyCode::Backspace, KeyModifiers::NONE);
        assert!(!command_picker_open(&input));
    }

    #[test]
    fn backspace_with_a_query_keeps_the_slash_and_the_picker() {
        let mut input = InputEditor::new();
        typed(&mut input, "/m");
        press(&mut input, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(input.buffer, "/");
        assert_eq!(input.cursor, 1);
        assert!(command_picker_open(&input));
    }

    #[test]
    fn command_picker_caret_edit_closes_before_plain_text_editing() {
        let mut input = InputEditor::new();
        typed(&mut input, "/abc");
        press(&mut input, KeyCode::Left, KeyModifiers::NONE);
        press(&mut input, KeyCode::Delete, KeyModifiers::NONE);
        typed(&mut input, "d");

        assert_eq!(input.buffer, "/abd");
        assert_eq!(input.cursor, input.buffer.len());
        assert!(!command_picker_open(&input));
    }

    #[test]
    fn argument_pickers_delete_keep_query_and_buffer_in_sync() {
        let prefix = "/permissions ";
        let mut list = ListPicker::new();
        list.set_items(vec!["manual".to_string()]);
        list.activate();
        let mut buffer: CompactString = prefix.into();
        let mut cursor = buffer.len();
        for code in [
            KeyCode::Char('a'),
            KeyCode::Char('b'),
            KeyCode::Char('c'),
            KeyCode::Left,
            KeyCode::Delete,
            KeyCode::Char('d'),
        ] {
            assert!(handle_prefixed_key(
                &mut buffer,
                &mut cursor,
                &mut list,
                prefix,
                KeyEvent::new(code, KeyModifiers::NONE),
            ));
        }
        assert_eq!(buffer, "/permissions abd");
        assert_eq!(list.query, "abd");

        let prefix = "/model ";
        let mut models = ModelsPicker::new();
        models.set_groups(Vec::new(), vec!["abcd".to_string()]);
        models.activate();
        let mut buffer: CompactString = prefix.into();
        let mut cursor = buffer.len();
        for code in [
            KeyCode::Char('a'),
            KeyCode::Char('b'),
            KeyCode::Char('c'),
            KeyCode::Left,
            KeyCode::Delete,
            KeyCode::Char('d'),
        ] {
            assert!(handle_models_key(
                &mut buffer,
                &mut cursor,
                &mut models,
                KeyEvent::new(code, KeyModifiers::NONE),
            ));
        }
        assert_eq!(buffer, "/model abd");
        assert_eq!(models.query, "abd");
    }

    #[test]
    fn editing_before_cjk_tail_keeps_picker_and_buffer_synchronized() {
        let mut input = InputEditor::new();
        input.load_text("日本");
        input.set_cursor(0);
        typed(&mut input, "/mo");
        press(&mut input, KeyCode::Left, KeyModifiers::NONE);
        press(&mut input, KeyCode::Delete, KeyModifiers::NONE);

        assert_eq!(press(&mut input, KeyCode::Tab, KeyModifiers::NONE), None);
        assert!(input.buffer.starts_with('/'));
        assert!(input.buffer.ends_with('本'));
        assert!(input.buffer.is_char_boundary(input.cursor));
    }

    #[test]
    fn accepting_stale_query_before_cjk_tail_uses_a_char_boundary() {
        let mut picker = ListPicker::with_static_commands();
        picker.activate();
        picker.char_input('m');
        picker.char_input('o');
        let mut buffer: CompactString = "/m日本".into();
        let mut cursor = 2;
        let empty: Vec<String> = Vec::new();
        let ctx = CommandPickerCtx {
            prompt_names: &empty,
            agent_names: &empty,
            theme_names: &empty,
            quick_model_names: &empty,
            live_model_names: &empty,
            provider_names: &empty,
            current_model: None,
            security_mode: None,
            file_workspace: None,
        };

        let (handled, _) = handle_command_key(
            &mut buffer,
            &mut cursor,
            &ctx,
            &mut picker,
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        );

        assert!(handled);
        assert_eq!(buffer, "/mode日本");
        assert!(buffer.is_char_boundary(cursor));
    }

    #[test]
    fn enter_on_a_command_typed_in_full_runs_it_in_one_press() {
        let mut input = InputEditor::new();
        typed(&mut input, "/help");
        assert_eq!(highlighted(&input).as_deref(), Some("/help"));

        let submitted = press(&mut input, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(submitted.as_deref(), Some("/help"));
        assert!(!command_picker_open(&input));
        assert_eq!(input.buffer, "");
    }

    #[test]
    fn enter_on_a_partial_command_inserts_the_highlight_without_submitting() {
        let mut input = InputEditor::new();
        typed(&mut input, "/hel");
        assert_eq!(press(&mut input, KeyCode::Enter, KeyModifiers::NONE), None);
        assert_eq!(input.buffer, "/help ");
        assert_eq!(input.cursor, input.buffer.len());
        assert!(!command_picker_open(&input));
    }

    #[test]
    fn enter_on_a_command_with_an_argument_picker_opens_that_picker() {
        let mut input = InputEditor::new();
        typed(&mut input, "/queue");
        assert_eq!(press(&mut input, KeyCode::Enter, KeyModifiers::NONE), None);
        assert_eq!(input.buffer, "/queue ");
        assert!(matches!(input.picker.as_ref(), Some(Picker::Prefixed(p, "/queue ")) if p.active));
    }

    /// mini-agent-pfej7: a space after `/model` or `/models` opens the model
    /// picker instead of going into the command query.
    #[test]
    fn space_after_a_full_command_opens_its_argument_picker() {
        for (command, prefix) in [("/model", "/model "), ("/models", "/models ")] {
            let mut input = InputEditor::new();
            input.set_quick_model_names(vec!["fast".to_string()]);
            input.set_live_model_names(vec!["org/a".to_string()]);
            typed(&mut input, command);
            assert!(command_picker_open(&input));
            typed(&mut input, " ");
            assert_eq!(input.buffer, prefix);
            assert_eq!(input.cursor, prefix.len());
            assert!(matches!(
                input.picker.as_ref(),
                Some(Picker::Models(p)) if p.active && p.prefix == prefix && p.query.is_empty()
            ));
            typed(&mut input, "org");
            assert_eq!(input.buffer, format!("{prefix}org"));
        }
    }

    /// A space after a command without an argument picker (or after a hidden
    /// alias) closes completion and types the space, like Tab would.
    #[test]
    fn space_after_a_full_command_without_argument_picker_closes_completion() {
        for command in ["/help", "/exit"] {
            let mut input = InputEditor::new();
            typed(&mut input, command);
            typed(&mut input, " x");
            assert_eq!(input.buffer, format!("{command} x"));
            assert!(!input.picker.as_ref().is_some_and(Picker::active));
        }
        // A partial command keeps the space in the query, as before.
        let mut input = InputEditor::new();
        typed(&mut input, "/mod ");
        assert!(command_picker_open(&input));
        assert_eq!(input.buffer, "/mod ");
    }

    /// mini-agent-cuux6: argument pickers opened from the command picker
    /// inherit monochrome mode.
    #[test]
    fn sub_pickers_inherit_monochrome_mode() {
        let mut input = InputEditor::new();
        input.set_monochrome(true);
        input.set_theme_names(vec!["dark".to_string()]);
        typed(&mut input, "/theme");
        press(&mut input, KeyCode::Enter, KeyModifiers::NONE);
        let Some(Picker::Prefixed(picker, "/theme ")) = input.picker.as_ref() else {
            panic!("/theme opens its argument picker");
        };
        assert!(picker.is_monochrome());

        let mut input = InputEditor::new();
        input.set_monochrome(true);
        input.set_quick_model_names(vec!["fast".to_string()]);
        typed(&mut input, "/model");
        press(&mut input, KeyCode::Tab, KeyModifiers::NONE);
        let Some(Picker::Models(picker)) = input.picker.as_ref() else {
            panic!("/model opens the model picker");
        };
        assert!(picker.is_monochrome());
    }

    fn input_with_mode(mode: crate::permission::SecurityMode) -> InputEditor {
        use crate::permission::PermissionConfigs;
        use crate::permission::checker::PermissionChecker;
        let checker = PermissionChecker::new(&PermissionConfigs::default(), mode, None, None)
            .expect("valid permission test configuration");
        let mut input = InputEditor::new();
        input.set_permission(Some(std::sync::Arc::new(std::sync::Mutex::new(checker))));
        input
    }

    #[test]
    fn enter_on_mode_opens_a_described_picker_with_the_current_mode_highlighted() {
        use crate::permission::SecurityMode;
        let mut input = input_with_mode(SecurityMode::Guarded);
        typed(&mut input, "/mode");
        assert_eq!(press(&mut input, KeyCode::Enter, KeyModifiers::NONE), None);
        assert_eq!(input.buffer, "/mode ");
        let Some(Picker::Prefixed(picker, "/mode ")) = input.picker.as_ref() else {
            panic!("/mode should open its argument picker");
        };
        assert!(picker.active);
        assert_eq!(picker.match_names(), SecurityMode::NAMES);
        assert_eq!(picker.selected_name(), Some("guarded"));

        let rows = picker.display_rows();
        for (row, mode) in rows.iter().zip(SecurityMode::all()) {
            assert!(row.starts_with(&mode.to_string()), "{row}");
            assert!(row.contains(mode.description()), "{row}");
            assert_eq!(row.ends_with("(current)"), mode == SecurityMode::Guarded);
        }

        typed(&mut input, "plan");
        assert_eq!(press(&mut input, KeyCode::Enter, KeyModifiers::NONE), None);
        assert_eq!(input.buffer, "/mode planwrite");
        assert_eq!(
            press(&mut input, KeyCode::Enter, KeyModifiers::NONE).as_deref(),
            Some("/mode planwrite")
        );
    }

    #[test]
    fn mode_without_a_permission_system_submits_for_the_text_listing() {
        let mut input = InputEditor::new();
        typed(&mut input, "/mode");
        assert_eq!(
            press(&mut input, KeyCode::Enter, KeyModifiers::NONE).as_deref(),
            Some("/mode")
        );
    }

    #[test]
    fn tab_inserts_the_highlight_and_shift_tab_moves_it_back() {
        let mut input = InputEditor::new();
        typed(&mut input, "/re");
        assert_eq!(highlighted(&input).as_deref(), Some("/reasoning"));

        press(&mut input, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(highlighted(&input).as_deref(), Some("/redo"));
        press(&mut input, KeyCode::BackTab, KeyModifiers::SHIFT);
        assert_eq!(highlighted(&input).as_deref(), Some("/reasoning"));
        press(&mut input, KeyCode::Down, KeyModifiers::NONE);
        press(&mut input, KeyCode::Tab, KeyModifiers::SHIFT);
        assert_eq!(highlighted(&input).as_deref(), Some("/reasoning"));

        assert_eq!(press(&mut input, KeyCode::Tab, KeyModifiers::NONE), None);
        assert_eq!(input.buffer, "/reasoning ");
        assert!(!command_picker_open(&input));
    }

    #[test]
    fn tab_without_matches_leaves_the_input_and_picker_alone() {
        let mut input = InputEditor::new();
        typed(&mut input, "/zzz");
        press(&mut input, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(input.buffer, "/zzz");
        assert!(command_picker_open(&input));
    }

    #[test]
    fn tab_inserts_the_highlight_in_the_argument_picker() {
        let mut input = InputEditor::new();
        input.set_prompt_names(vec!["alpha".to_string(), "beta".to_string()]);
        typed(&mut input, "/prompt");
        press(&mut input, KeyCode::Enter, KeyModifiers::NONE);
        typed(&mut input, "be");
        press(&mut input, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(input.buffer, "/prompt beta");
        assert!(!input.picker.as_ref().is_some_and(Picker::active));
    }

    #[test]
    fn tab_inserts_the_highlighted_path_in_the_file_picker() {
        let mut picker = FilePicker::new();
        picker.test_set_cache(vec![
            PathBuf::from("src/main.rs"),
            PathBuf::from("README.md"),
        ]);
        let mut buffer: CompactString = "see @".into();
        let mut cursor = buffer.len();
        for c in "main".chars() {
            handle_file_key(
                &mut buffer,
                &mut cursor,
                &mut picker,
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            );
        }
        assert!(handle_file_key(
            &mut buffer,
            &mut cursor,
            &mut picker,
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)
        ));
        assert_eq!(buffer, "see src/main.rs");
        assert_eq!(cursor, buffer.len());
        assert!(!picker.active);
    }

    #[test]
    fn prefix_matches_rank_before_substring_matches() {
        let mut picker = ListPicker::with_static_commands();
        picker.activate();
        for c in "re".chars() {
            picker.char_input(c);
        }
        assert_eq!(picker.selected_name(), Some("/reasoning"));
        let position = |name: &str| picker.matches().position(|m| m == name).unwrap();
        assert!(position("/rewind") < position("/compress"));

        let mut picker = ListPicker::with_static_commands();
        picker.activate();
        for c in "mod".chars() {
            picker.char_input(c);
        }
        assert_eq!(&picker.match_names()[..2], ["/mode", "/model"]);
    }

    #[test]
    fn match_rank_orders_exact_prefix_boundary_then_substring() {
        assert_eq!(match_rank("/model", "model"), Some(0));
        assert_eq!(match_rank("/model", "/mod"), Some(1));
        assert_eq!(match_rank("/subagent-model", "sub"), Some(1));
        assert_eq!(match_rank("/drop-all", "all"), Some(2));
        assert_eq!(match_rank("/compress", "re"), Some(3));
        assert_eq!(match_rank("/compress", "xyz"), None);
        assert_eq!(match_rank("Café", "caf"), Some(1));
    }

    #[test]
    fn ties_keep_the_callers_item_order() {
        let mut picker = ListPicker::new();
        picker.set_items(vec!["zeta".to_string(), "alpha".to_string()]);
        picker.activate();
        assert_eq!(picker.match_names(), ["zeta", "alpha"]);
    }

    #[test]
    fn command_list_is_sorted_unique_and_includes_feature_commands() {
        let commands = available_commands();
        let mut sorted = commands.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(commands, sorted);
        #[cfg(feature = "goal")]
        assert!(commands.contains(&"/goal"));
    }

    #[test]
    fn picker_entries_are_drawn_without_control_characters() {
        use crate::ui::pickers::display_safe;
        assert_eq!(display_safe("src/main.rs"), "src/main.rs");
        assert_eq!(display_safe("evil\x1b[2Jname"), "evil\u{fffd}[2Jname");
        assert_eq!(display_safe("two\nlines\r"), "two\u{fffd}lines\u{fffd}");
        assert_eq!(display_safe("日本\u{9b}x"), "日本\u{fffd}x");
    }

    /// mini-agent-2o379: a file or model name cannot reorder or hide part of
    /// itself with bidi or zero-width format characters.
    #[test]
    fn picker_entries_are_drawn_without_bidi_or_zero_width_format_characters() {
        use crate::ui::pickers::display_safe;
        assert_eq!(
            display_safe("invoice\u{202E}fdp.exe"),
            "invoice\u{fffd}fdp.exe"
        );
        assert_eq!(
            display_safe(
                "a\u{2066}b\u{2069}c\u{200E}d\u{061C}e\u{2029}f\u{FEFF}g\u{2060}h\u{200B}i"
            ),
            "a\u{fffd}b\u{fffd}c\u{fffd}d\u{fffd}e\u{fffd}f\u{fffd}g\u{fffd}h\u{fffd}i"
        );
        // Right-to-left scripts and ZWJ/ZWNJ sequences are legitimate.
        for name in [
            "שלום.txt",
            "مرحبا.md",
            "👨\u{200D}👩\u{200D}👧",
            "می\u{200C}خواهم",
        ] {
            assert!(
                matches!(display_safe(name), std::borrow::Cow::Borrowed(_)),
                "{name}"
            );
        }
    }

    #[test]
    fn picker_window_ends_above_the_floor_and_follows_the_selection() {
        let window = |top_row, start, end| PickerWindow {
            top_row,
            start,
            end,
        };
        assert_eq!(picker_window(26, 0, 38, 0), window(16, 0, 10));
        assert_eq!(picker_window(26, 0, 3, 2), window(23, 0, 3));
        assert_eq!(picker_window(26, 0, 38, 20), window(16, 15, 25));
        assert_eq!(picker_window(4, 1, 38, 0), window(1, 0, 3));
        assert_eq!(picker_window(0, 0, 38, 5), window(0, 5, 5));
    }
}

// --- `!` completion from previously run shell commands (mini-agent-356ht) ---

mod bang_history_picker {
    use super::*;
    use crate::ui::pickers::bang::bang_history;
    use compact_str::CompactString;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn press(input: &mut InputEditor, code: KeyCode) -> Option<CompactString> {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        if input.picker.as_ref().is_some_and(Picker::active) && input.handle_picker_key(key) {
            return None;
        }
        input.handle_key(key)
    }

    fn typed(input: &mut InputEditor, text: &str) {
        for c in text.chars() {
            assert_eq!(press(input, KeyCode::Char(c)), None);
        }
    }

    /// Submit each line as the user would, oldest first.
    fn editor_with_history(lines: &[&str]) -> InputEditor {
        let mut input = InputEditor::new();
        for line in lines {
            typed(&mut input, line);
            if input.picker.as_ref().is_some_and(Picker::active) {
                input.picker = None;
            }
            assert_eq!(press(&mut input, KeyCode::Enter).as_deref(), Some(*line));
        }
        input
    }

    fn suggestions(input: &InputEditor) -> Option<Vec<String>> {
        match input.picker.as_ref() {
            Some(Picker::Bang(p)) if p.active => {
                Some(p.matches().map(str::to_string).collect::<Vec<_>>())
            }
            _ => None,
        }
    }

    // mini-agent-imih0: the editor's reverse history search end to end.
    #[test]
    fn imih0_reverse_search_filters_history_and_restores_the_draft() {
        let mut input = editor_with_history(&["deploy staging", "cargo test --lib", "cargo fmt"]);
        typed(&mut input, "draft");
        input.start_history_search();
        assert!(input.history_search_active());
        assert_eq!(input.buffer, "");
        typed(&mut input, "test");
        match input.picker.as_ref() {
            Some(Picker::History(p, _)) => {
                assert_eq!(p.matches().collect::<Vec<_>>(), vec!["cargo test --lib"]);
            }
            _ => panic!("history search must stay open"),
        }
        assert_eq!(
            press(&mut input, KeyCode::Enter),
            None,
            "Enter inserts, never submits"
        );
        assert_eq!(input.buffer, "cargo test --lib");
        assert!(!input.history_search_active());
        input.load_text("second draft");
        input.start_history_search();
        input.history_search_next();
        assert_eq!(press(&mut input, KeyCode::Esc), None);
        assert_eq!(input.buffer, "second draft");
    }

    #[test]
    fn bang_history_is_newest_first_deduplicated_and_shell_only() {
        let history = [
            "!ls -la",
            "explain this",
            "!cargo test",
            "/help",
            "!ls -la",
            "!  git status  ",
            "!",
            "!echo a\necho b",
        ];
        assert_eq!(
            bang_history(&history),
            vec!["git status", "ls -la", "cargo test"]
        );
    }

    #[test]
    fn bang_history_is_empty_without_shell_commands() {
        assert!(bang_history(&["hello", "/model"]).is_empty());
        assert!(bang_history::<&str>(&[]).is_empty());
    }

    #[test]
    fn no_history_means_no_picker_and_bang_types_plainly() {
        let mut input = editor_with_history(&["hello"]);
        typed(&mut input, "!ls");
        assert_eq!(suggestions(&input), None);
        assert_eq!(input.buffer, "!ls");
    }

    #[test]
    fn bang_at_start_lists_recent_commands_and_ranks_prefix_matches_first() {
        let mut input =
            editor_with_history(&["!cargo test", "!git status", "!echo cargo", "!cargo fmt"]);
        typed(&mut input, "!");
        assert_eq!(
            suggestions(&input).unwrap(),
            vec!["cargo fmt", "echo cargo", "git status", "cargo test"]
        );

        typed(&mut input, "car");
        assert_eq!(input.buffer, "!car");
        assert_eq!(
            suggestions(&input).unwrap(),
            vec!["cargo fmt", "cargo test", "echo cargo"],
            "prefix matches (newest first) come before substring matches"
        );
    }

    #[test]
    fn enter_takes_the_highlight_then_submits_on_the_next_press() {
        let mut input = editor_with_history(&["!cargo test"]);
        typed(&mut input, "!ca");
        assert_eq!(press(&mut input, KeyCode::Enter), None);
        assert_eq!(input.buffer, "!cargo test");
        assert_eq!(input.cursor, input.buffer.len());
        assert_eq!(suggestions(&input), None);
        assert_eq!(
            press(&mut input, KeyCode::Enter).as_deref(),
            Some("!cargo test")
        );
    }

    #[test]
    fn enter_submits_a_command_typed_in_full_or_one_without_matches() {
        let mut input = editor_with_history(&["!ls"]);
        typed(&mut input, "!ls");
        assert_eq!(press(&mut input, KeyCode::Enter).as_deref(), Some("!ls"));

        typed(&mut input, "!pwd");
        assert_eq!(suggestions(&input).unwrap(), Vec::<String>::new());
        assert_eq!(press(&mut input, KeyCode::Enter).as_deref(), Some("!pwd"));
    }

    #[test]
    fn esc_closes_without_discarding_the_typed_command() {
        let mut input = editor_with_history(&["!cargo test"]);
        typed(&mut input, "!cargo b");
        assert_eq!(press(&mut input, KeyCode::Esc), None);
        assert_eq!(input.buffer, "!cargo b");
        assert_eq!(suggestions(&input), None);
    }

    #[test]
    fn backspace_on_the_bare_bang_deletes_it() {
        let mut input = editor_with_history(&["!ls"]);
        typed(&mut input, "!");
        assert!(suggestions(&input).is_some());
        assert_eq!(press(&mut input, KeyCode::Backspace), None);
        assert_eq!(input.buffer, "");
        assert_eq!(input.cursor, 0);
        assert_eq!(suggestions(&input), None);
    }

    #[test]
    fn tab_inserts_the_highlight_and_down_moves_it() {
        let mut input = editor_with_history(&["!make", "!ls"]);
        typed(&mut input, "!");
        assert_eq!(press(&mut input, KeyCode::Down), None);
        assert_eq!(press(&mut input, KeyCode::Tab), None);
        assert_eq!(input.buffer, "!make");
    }

    #[test]
    fn bang_mid_buffer_does_not_open_the_picker() {
        let mut input = editor_with_history(&["!ls"]);
        typed(&mut input, "hi !");
        assert_eq!(suggestions(&input), None);
        assert_eq!(input.buffer, "hi !");
    }
}

/// Ctrl/Alt chords in pickers: they never type their letter into the query,
/// Ctrl+W deletes the query word, and a space ends an `@` mention.
mod picker_chords {
    use super::*;
    use crate::ui::pickers::handlers::{handle_file_key, handle_models_key};
    use compact_str::CompactString;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn press(input: &mut InputEditor, key: KeyEvent) -> Option<CompactString> {
        if input.picker.as_ref().is_some_and(Picker::active) && input.handle_picker_key(key) {
            return None;
        }
        input.handle_key(key)
    }

    fn typed(input: &mut InputEditor, text: &str) {
        for c in text.chars() {
            press(input, KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn alt(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)
    }

    fn picker_open(input: &InputEditor) -> bool {
        input.picker.as_ref().is_some_and(Picker::active)
    }

    /// An active file picker over a fixed cache with `buffer` ending in `@`.
    fn file_picker(buffer: &str) -> (CompactString, usize, FilePicker) {
        let mut picker = FilePicker::new();
        picker.activate();
        picker.test_set_cache(vec![PathBuf::from("src/main.rs")]);
        let buffer: CompactString = buffer.into();
        let cursor = buffer.len();
        (buffer, cursor, picker)
    }

    #[test]
    fn command_picker_ignores_chords_and_ctrl_w_deletes_the_query() {
        let mut input = InputEditor::new();
        typed(&mut input, "/mo");
        for key in [alt('b'), alt('l'), ctrl('a'), ctrl('g')] {
            press(&mut input, key);
            assert_eq!(input.buffer, "/mo", "{key:?} must not type");
            assert_eq!(input.cursor, 3);
            assert!(picker_open(&input));
        }

        press(&mut input, ctrl('w'));
        assert_eq!(input.buffer, "/");
        assert_eq!(input.cursor, 1);
        assert!(picker_open(&input));

        press(&mut input, ctrl('w'));
        assert_eq!(input.buffer, "");
        assert!(!picker_open(&input));
    }

    #[test]
    fn prefixed_picker_ignores_chords_and_ctrl_w_deletes_the_query() {
        let mut input = InputEditor::new();
        typed(&mut input, "/queue");
        press(
            &mut input,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        typed(&mut input, "cl");
        press(&mut input, alt('f'));
        assert_eq!(input.buffer, "/queue cl");
        press(&mut input, ctrl('w'));
        assert_eq!(input.buffer, "/queue ");
        assert_eq!(input.cursor, "/queue ".len());
        assert!(picker_open(&input));
    }

    #[test]
    fn models_picker_ignores_chords() {
        let mut picker = ModelsPicker::new();
        picker.set_groups(vec!["fast".to_string()], vec![]);
        picker.activate();
        let mut buffer: CompactString = "/models ".into();
        let mut cursor = buffer.len();
        for key in [
            KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE),
            alt('x'),
        ] {
            assert!(handle_models_key(
                &mut buffer,
                &mut cursor,
                &mut picker,
                key
            ));
        }
        assert_eq!(buffer, "/models f");
        assert!(handle_models_key(
            &mut buffer,
            &mut cursor,
            &mut picker,
            ctrl('w')
        ));
        assert_eq!(buffer, "/models ");
        assert_eq!(cursor, buffer.len());
    }

    #[test]
    fn file_picker_ignores_chords_and_ctrl_w_deletes_query_then_at() {
        let (mut buffer, mut cursor, mut picker) = file_picker("see @");
        for key in [
            KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            alt('l'),
            ctrl('b'),
        ] {
            assert!(handle_file_key(&mut buffer, &mut cursor, &mut picker, key));
        }
        assert_eq!(buffer, "see @ma");
        assert_eq!(picker.query, "ma");

        assert!(handle_file_key(
            &mut buffer,
            &mut cursor,
            &mut picker,
            ctrl('w')
        ));
        assert_eq!(buffer, "see @");
        assert_eq!(cursor, buffer.len());
        assert!(picker.active);

        assert!(handle_file_key(
            &mut buffer,
            &mut cursor,
            &mut picker,
            ctrl('w')
        ));
        assert_eq!(buffer, "see ");
        assert!(!picker.active);
    }

    #[test]
    fn altgr_characters_still_reach_the_file_query() {
        let (mut buffer, mut cursor, mut picker) = file_picker("@");
        let altgr_backslash = KeyEvent::new(
            KeyCode::Char('\\'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        );
        assert!(handle_file_key(
            &mut buffer,
            &mut cursor,
            &mut picker,
            altgr_backslash
        ));
        assert_eq!(buffer, "@\\");
        assert_eq!(picker.query, "\\");
    }

    #[test]
    fn space_closes_the_file_picker_and_enter_then_submits() {
        let (buffer, cursor, mut picker) = file_picker("see @");
        picker.char_input('x');
        let mut input = InputEditor::new();
        input.buffer = format!("{buffer}x").into();
        input.cursor = cursor + 1;
        input.picker = Some(Picker::File(picker));

        press(
            &mut input,
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        );
        assert_eq!(input.buffer, "see @x ");
        assert!(!picker_open(&input));
        let submitted = press(
            &mut input,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert_eq!(submitted.as_deref(), Some("see @x "));
    }

    #[test]
    fn pasting_text_with_a_space_into_the_file_picker_keeps_the_rest_plain() {
        let (buffer, cursor, picker) = file_picker("@");
        let mut input = InputEditor::new();
        input.buffer = buffer;
        input.cursor = cursor;
        input.picker = Some(Picker::File(picker));

        input.handle_paste("main and more".to_string());
        assert_eq!(input.buffer, "@main and more");
        assert_eq!(input.cursor, input.buffer.len());
        assert!(!picker_open(&input));
    }
}

/// Caret keys while a query picker is open (mini-agent-v45ts): the picker
/// mirrors its query into the buffer, so moving or deleting at the caret
/// behind its back must close it first, and nothing may panic inside a
/// multi-byte character.
mod caret_keys_close_query_pickers {
    use super::*;
    use compact_str::CompactString;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn press(input: &mut InputEditor, code: KeyCode) -> Option<CompactString> {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        if input.picker.as_ref().is_some_and(Picker::active) && input.handle_picker_key(key) {
            return None;
        }
        input.handle_key(key)
    }

    fn typed(input: &mut InputEditor, text: &str) {
        for c in text.chars() {
            press(input, KeyCode::Char(c));
        }
    }

    fn picker_open(input: &InputEditor) -> bool {
        input.picker.as_ref().is_some_and(Picker::active)
    }

    #[test]
    fn left_in_the_command_picker_then_typing_and_delete_stay_coherent() {
        let mut input = InputEditor::new();
        typed(&mut input, "/é");
        assert!(picker_open(&input));
        press(&mut input, KeyCode::Left);
        assert!(!picker_open(&input), "Left closes the picker");
        assert_eq!(input.cursor, 1);
        typed(&mut input, "x");
        assert_eq!(input.buffer, "/xé");
        assert_eq!(input.cursor, 2);
        // Used to panic: the caret sat inside 'é'.
        press(&mut input, KeyCode::Delete);
        assert_eq!(input.buffer, "/x");
        assert_eq!(input.cursor, 2);
    }

    #[test]
    fn caret_keys_close_every_query_picker_and_edit_as_plain_text() {
        for code in [KeyCode::Left, KeyCode::Right, KeyCode::Delete] {
            let mut input = InputEditor::new();
            input.set_prompt_names(vec!["café".to_string()]);
            typed(&mut input, "/prompt");
            press(&mut input, KeyCode::Enter);
            typed(&mut input, "ca");
            assert!(picker_open(&input));
            press(&mut input, code);
            assert!(!picker_open(&input), "{code:?}");
            typed(&mut input, "é");
            assert!(input.buffer.is_char_boundary(input.cursor));
            let expected = match code {
                KeyCode::Left => "/prompt céa",
                _ => "/prompt caé",
            };
            assert_eq!(input.buffer, expected, "{code:?}");
        }
    }

    #[test]
    fn caret_keys_close_the_file_picker() {
        let mut input = InputEditor::new();
        let mut picker = FilePicker::new();
        picker.test_set_cache(vec![PathBuf::from("README.md")]);
        picker.activate();
        input.buffer = "see @".into();
        input.cursor = input.buffer.len();
        input.picker = Some(Picker::File(picker));
        typed(&mut input, "rea");
        press(&mut input, KeyCode::Left);
        assert!(!picker_open(&input));
        typed(&mut input, "d");
        assert_eq!(input.buffer, "see @reda");
    }

    #[test]
    fn a_click_that_moves_the_caret_closes_the_picker() {
        let mut input = InputEditor::new();
        typed(&mut input, "/mo");
        input.set_cursor(3);
        assert!(picker_open(&input), "a click at the caret changes nothing");
        input.set_cursor(1);
        assert!(!picker_open(&input));
        typed(&mut input, "x");
        assert_eq!(input.buffer, "/xmo");
    }

    /// mini-agent-mr5xb: completing an earlier `@` mention must edit that
    /// mention, not the last `@` in the buffer.
    #[test]
    fn completing_an_earlier_mention_leaves_later_mentions_alone() {
        for (query, key, expected, caret) in [
            ("rea", KeyCode::Enter, "fix README.md and @b", 13),
            ("rea", KeyCode::Tab, "fix README.md and @b", 13),
            ("rea", KeyCode::Esc, "fix  and @b", 4),
            ("", KeyCode::Backspace, "fix  and @b", 4),
        ] {
            let mut input = InputEditor::new();
            input.load_text("fix  and @b");
            input.set_cursor(4);
            typed(&mut input, "@");
            let Some(Picker::File(picker)) = input.picker.as_mut() else {
                panic!("@ after a space opens the file picker");
            };
            picker.test_set_cache(vec![PathBuf::from("README.md")]);
            typed(&mut input, query);
            press(&mut input, key);
            assert_eq!(input.buffer, expected, "{key:?}");
            assert_eq!(input.cursor, caret, "{key:?}");
        }
    }

    #[test]
    fn a_stale_caret_inside_a_character_is_clamped_before_editing() {
        let mut input = InputEditor::new();
        input.buffer = "aé".into();
        input.cursor = 2; // inside 'é'
        press(&mut input, KeyCode::Delete);
        assert_eq!(input.buffer, "a");
        assert_eq!(input.cursor, 1);
    }
}
