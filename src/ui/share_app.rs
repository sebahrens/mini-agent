//! `/share confirm` as a cancellable background upload.
//!
//! The upload can take up to its request timeout. Running it inline would
//! hold the event loop (no keys, no redraw) for that long, so it runs as a
//! task that reports through [`UserEvent::ShareDone`]; Esc aborts it.
use super::*;
use crate::extras::export::GistShare;

/// The request remains active until the App consumes its completion or cancels it.
pub(super) struct ShareRequest {
    id: u64,
    session_id: compact_str::CompactString,
    abort: tokio::task::AbortHandle,
}

impl Drop for ShareRequest {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

/// Whether the submitted text is `/unshare`.
pub(super) fn is_unshare(text: &str) -> bool {
    text.split_whitespace().collect::<Vec<_>>() == ["/unshare"]
}

/// Whether the submitted text is the confirming form of `/share`.
pub(super) fn is_confirm(text: &str) -> bool {
    matches!(
        text.split_whitespace().collect::<Vec<_>>().as_slice(),
        ["/share", "confirm"]
    )
}

impl App<'_> {
    fn spawn_share_request(
        &mut self,
        work: impl Future<Output = Result<GistShare, String>> + Send + 'static,
    ) -> tokio::task::JoinHandle<()> {
        self.share_request_id = self.share_request_id.wrapping_add(1);
        let id = self.share_request_id;
        let tx = self.user_tx.clone();
        let task = tokio::spawn(async move {
            let result = work.await;
            let _ = tx.send(UserEvent::ShareDone { id, result }).await;
        });
        self.share_request = Some(ShareRequest {
            id,
            session_id: self.ui.session.id.clone(),
            abort: task.abort_handle(),
        });
        task
    }

    /// Render the export and upload it in the background.
    pub(super) fn start_share(&mut self) -> anyhow::Result<()> {
        if self.share_request.is_some() {
            self.renderer.write_line(
                "a share upload is already running (Esc cancels it)",
                C_ERROR,
            )?;
            return Ok(());
        }
        let session = &*self.ui.session;
        let filename = crate::ui::slash::default_export_filename(&session.id);
        let html = crate::extras::export::session_to_html(session);
        let description = if session.name.is_empty() {
            "mini-agent session".to_string()
        } else {
            format!("mini-agent session: {}", session.name)
        };
        self.renderer.write_line(
            &format!(
                "uploading {} to gist.github.com… (Esc cancels)",
                crate::byte_text::format_bytes(html.len() as u64)
            ),
            C_AGENT,
        )?;
        let existing = session.shared_gist_id.as_ref().map(|id| id.to_string());
        self.spawn_share_request(async move {
            crate::extras::export::share_gist(&filename, &html, &description, existing.as_deref())
                .await
                .map_err(|error| error.to_string())
        });
        Ok(())
    }

    /// Delete the session's shared gist (`/unshare`) and forget its id.
    pub(super) fn start_unshare(&mut self) -> anyhow::Result<()> {
        let Some(id) = self.ui.session.shared_gist_id.clone() else {
            self.renderer.write_line(
                "this session has no shared gist (nothing to unshare)",
                C_AGENT,
            )?;
            return Ok(());
        };
        if self.share_request.is_some() {
            self.renderer.write_line(
                "a share request is already running (Esc cancels it)",
                C_ERROR,
            )?;
            return Ok(());
        }
        self.renderer
            .write_line("deleting the shared gist… (Esc cancels)", C_AGENT)?;
        self.spawn_share_request(async move {
            crate::extras::export::unshare_gist(&id)
                .await
                .map(|source| GistShare {
                    url: String::new(),
                    id: String::new(),
                    updated: false,
                    source,
                })
                .map_err(|error| error.to_string())
        });
        Ok(())
    }

    /// Report a finished upload or deletion. An empty URL marks a deletion.
    pub(super) fn finish_share(
        &mut self,
        id: u64,
        result: Result<GistShare, String>,
    ) -> anyhow::Result<()> {
        if self.share_request.as_ref().is_none_or(|work| work.id != id) {
            return Ok(());
        }
        let request = self.share_request.take().expect("matching share request");
        if request.session_id != self.ui.session.id {
            self.renderer
                .write_line("Share request finished for a different session", C_ERROR)?;
            return Ok(());
        }
        match result {
            Ok(share) if share.url.is_empty() => {
                self.ui.session.shared_gist_id = None;
                let _ = self.save_session();
                self.renderer.write_line(
                    &format!(
                        "unshared: the gist was deleted (via {})",
                        share.source.label()
                    ),
                    C_AGENT,
                )?
            }
            Ok(share) => {
                self.ui.session.shared_gist_id = Some(share.id.as_str().into());
                let _ = self.save_session();
                let verb = if share.updated {
                    "updated"
                } else {
                    "shared as"
                };
                self.renderer.write_line(
                    &format!(
                        "{verb} secret gist: {} (via {}; /unshare deletes it)",
                        share.url,
                        share.source.label()
                    ),
                    C_AGENT,
                )?
            }
            Err(error) => self
                .renderer
                .write_line(&format!("share failed: {error}"), C_ERROR)?,
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extras::export::TokenSource;

    fn fixture<'a>(
        root: &std::path::Path,
        cli: &'a crate::cli::Cli,
        cfg: &'a config::Config,
        session: &'a mut Session,
        context: &'a mut crate::context::ContextFiles,
    ) -> App<'a> {
        let workspace = Arc::new(crate::paths::WorkspaceBinding::capture(root).unwrap());
        super::super::test_support::fixture_app(UiContext::new(
            cli,
            cfg,
            session,
            context,
            workspace.clone(),
            crate::provider::create_client(
                "openrouter",
                Some("unused"),
                cfg.custom_providers_map(),
                None,
            )
            .unwrap(),
            None,
            None,
            crate::sandbox::Sandbox::new(false, "none").with_workspace_binding(workspace),
            None,
        ))
    }

    fn gist(id: &str) -> GistShare {
        GistShare {
            url: format!("https://gist.github.com/test/{id}"),
            id: id.to_owned(),
            updated: false,
            source: TokenSource::GithubToken,
        }
    }

    #[test]
    fn unshare_is_recognised_exactly() {
        assert!(is_unshare("/unshare"));
        assert!(is_unshare(" /unshare "));
        assert!(!is_unshare("/unshare now"));
    }

    #[test]
    fn only_the_confirming_form_starts_an_upload() {
        assert!(is_confirm("/share confirm"));
        assert!(is_confirm("  /share   confirm "));
        assert!(!is_confirm("/share"));
        assert!(!is_confirm("/share confirm now"));
        assert!(!is_confirm("/share other"));
    }

    #[tokio::test]
    async fn typing_preserves_a_share_request_and_escape_only_cancels_the_share() {
        let root = crate::tests::OwnedTestDirectory::new("share-escape");
        let cli = crate::cli::Cli {
            no_session: true,
            ..Default::default()
        };
        let cfg = config::Config::default();
        let mut context = crate::context::load(true);
        let mut session = Session::new("openrouter", "fixture", 128_000, "");
        let mut app = fixture(root.path(), &cli, &cfg, &mut session, &mut context);
        let task = app.spawn_share_request(std::future::pending());
        app.run.is_running = true;
        for code in [KeyCode::Char('x'), KeyCode::Esc] {
            let event = UserEvent::Key(KeyEvent::new(code, KeyModifiers::NONE));
            assert!(
                crate::startup::heap_future(|| app.handle_user_event(event))
                    .await
                    .unwrap()
                    .is_continue()
            );
            if code == KeyCode::Char('x') {
                assert_eq!(app.input.buffer, "x");
                assert!(app.share_request.is_some());
            }
        }
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(app.share_request.is_none());
        assert!(app.run.is_running);
        assert!(app.rewind_escape.is_none());
        assert!(app.renderer.captured_output().contains("share cancelled"));
    }

    #[tokio::test]
    async fn share_completion_never_crosses_request_or_session_boundaries() {
        let root = crate::tests::OwnedTestDirectory::new("share-completion");
        let cli = crate::cli::Cli {
            no_session: true,
            ..Default::default()
        };
        let cfg = config::Config::default();
        let mut context = crate::context::load(true);
        let mut session = Session::new("openrouter", "fixture", 128_000, "");
        session.shared_gist_id = Some("original".into());
        let origin = session.id.clone();
        let mut app = fixture(root.path(), &cli, &cfg, &mut session, &mut context);
        let first = app.spawn_share_request(async { Ok(gist("stale")) });
        first.await.unwrap();
        let stale = app.user_rx.try_recv().unwrap();
        crate::startup::heap_future(|| app.run_slash_command("/fork"))
            .await
            .unwrap();
        assert_eq!(app.ui.session.id, origin);
        assert!(
            app.renderer
                .captured_output()
                .contains("Finish or cancel the share request")
        );

        drop(app.share_request.take());
        let next = app.spawn_share_request(async { Ok(gist("new")) });
        next.await.unwrap();
        let completion = app.user_rx.try_recv().unwrap();
        assert!(
            crate::startup::heap_future(|| app.handle_user_event(stale))
                .await
                .unwrap()
                .is_continue()
        );
        assert_eq!(app.ui.session.shared_gist_id.as_deref(), Some("original"));
        assert!(app.share_request.is_some());

        app.ui.session.id = "other-session".into();
        assert!(
            crate::startup::heap_future(|| app.handle_user_event(completion))
                .await
                .unwrap()
                .is_continue()
        );
        assert_eq!(app.ui.session.shared_gist_id.as_deref(), Some("original"));
        assert!(app.share_request.is_none());

        app.spawn_share_request(async { Ok(gist("current")) })
            .await
            .unwrap();
        let completion = app.user_rx.try_recv().unwrap();
        assert!(
            crate::startup::heap_future(|| app.handle_user_event(completion))
                .await
                .unwrap()
                .is_continue()
        );
        assert_eq!(app.ui.session.shared_gist_id.as_deref(), Some("current"));
        assert!(app.share_request.is_none());
    }
}
