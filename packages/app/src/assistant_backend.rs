//! Panel keys and the calls into `bdag_assistant` (feature `assistant`).

use bdag_theme::Tone;
use bmux_keyboard::{KeyCode, KeyStroke};
use bmux_tui_runtime::Update;

use crate::field::FieldOutcome;
use crate::msg::Msg;
use crate::state::{App, Focus};

impl App {
    /// Keys while the panel has focus. `None` passes the key on.
    pub fn on_assistant_key(&mut self, key: KeyStroke) -> Option<Update<Msg>> {
        if let Some(request_id) = self.assistant.pending_permission() {
            let answer = match key.key {
                KeyCode::Char('y') | KeyCode::Enter => Some((true, false)),
                KeyCode::Char('a') => Some((true, true)),
                KeyCode::Char('n') | KeyCode::Escape => Some((false, false)),
                KeyCode::Char('d') => Some((false, true)),
                _ => None,
            };
            if let Some((approve, remember)) = answer {
                return Some(self.assistant_resolve(request_id, approve, remember));
            }
            return match key.key {
                KeyCode::Tab => None,
                _ => Some(Update::none()),
            };
        }
        if key.modifiers.alt {
            return match key.key {
                KeyCode::Char('n') => Some(self.assistant_new()),
                KeyCode::Char('h') => Some(self.assistant_history()),
                KeyCode::Char('m') => {
                    let n = self.assistant.models.len();
                    if n > 0 {
                        self.assistant.model = match self.assistant.model {
                            None => Some(0),
                            Some(i) if i + 1 < n => Some(i + 1),
                            Some(_) => None,
                        };
                        let label = self
                            .assistant
                            .model_choice()
                            .map_or_else(|| "default model".to_owned(), |m| m.label);
                        self.toast(Tone::Info, format!("Model: {label}"));
                    }
                    Some(Update::redraw())
                }
                KeyCode::Char('o') => {
                    let id = self.assistant.composer.take();
                    Some(self.assistant_open(id.trim().to_owned()))
                }
                KeyCode::Left => {
                    self.assistant.width = self.assistant.width.saturating_add(4).min(140);
                    Some(Update::redraw())
                }
                KeyCode::Right => {
                    self.assistant.width = self.assistant.width.saturating_sub(4).max(36);
                    Some(Update::redraw())
                }
                _ => Some(Update::none()),
            };
        }
        match key.key {
            KeyCode::Tab => None,
            KeyCode::Escape => {
                if self.assistant.busy() && self.assistant.composer.is_empty() {
                    return Some(self.assistant_cancel());
                }
                self.focus = Focus::List;
                Some(Update::redraw())
            }
            KeyCode::Enter => {
                let text = self.assistant.composer.value().trim().to_owned();
                if text.is_empty() {
                    return Some(Update::none());
                }
                self.assistant.composer.clear();
                self.assistant.scroll = 0;
                Some(self.assistant_submit(text))
            }
            KeyCode::PageUp => {
                self.assistant.scroll += 10;
                Some(Update::redraw())
            }
            KeyCode::PageDown => {
                self.assistant.scroll = self.assistant.scroll.saturating_sub(10);
                Some(Update::redraw())
            }
            _ => match self.assistant.composer.handle_key(key) {
                FieldOutcome::Changed => Some(Update::redraw()),
                FieldOutcome::Ignored => Some(Update::none()),
            },
        }
    }
}

#[cfg(not(feature = "assistant"))]
impl App {
    /// Start the assistant (no-op without the feature).
    pub const fn start_assistant(&mut self) -> Update<Msg> {
        Update::none()
    }

    /// The env changed (no-op without the feature).
    pub const fn assistant_env_changed(&mut self) {}

    fn unavailable(&mut self) -> Update<Msg> {
        if let crate::assistant::Status::Off(reason) = &self.assistant.status {
            let reason = reason.clone();
            self.toast(Tone::Warning, reason);
        }
        Update::redraw()
    }

    fn assistant_submit(&mut self, _text: String) -> Update<Msg> {
        self.unavailable()
    }

    fn assistant_cancel(&mut self) -> Update<Msg> {
        self.unavailable()
    }

    fn assistant_resolve(&mut self, _id: String, _approve: bool, _remember: bool) -> Update<Msg> {
        self.unavailable()
    }

    fn assistant_new(&mut self) -> Update<Msg> {
        self.unavailable()
    }

    fn assistant_history(&mut self) -> Update<Msg> {
        self.unavailable()
    }

    fn assistant_open(&mut self, _id: String) -> Update<Msg> {
        self.unavailable()
    }
}

#[cfg(feature = "assistant")]
mod backend {
    use bdag_assistant::{Assistant, AssistantOptions, EnvContext};
    use bdag_assistant_models::AssistantEvent;
    use bdag_theme::Tone;
    use bmux_tui_runtime::{Command, CommandKey, Update};

    use crate::assistant::Status;
    use crate::msg::Msg;
    use crate::state::App;
    use crate::tasks::on_tokio;

    impl App {
        fn env_context(&self) -> Option<EnvContext> {
            Some(EnvContext {
                name: self.env_name.clone(),
                profile: self.env.clone(),
                client: self.client.clone()?,
                source: bdag_config::source_path(&self.config),
            })
        }

        /// Attach to Bcode (once; the panel's first open).
        pub fn start_assistant(&mut self) -> Update<Msg> {
            if self.assistant.status != Status::Idle {
                return Update::redraw();
            }
            let Some(env) = self.env_context() else {
                return Update::redraw();
            };
            self.assistant.status = Status::Connecting;
            let options = AssistantOptions::new(
                &self.config.assistant,
                self.launch_bcode.as_deref().map(bdag_config::expand_home),
                env,
            );
            let hub = self.hub.clone();
            Update::redraw().with_command(Command::start_if_idle(
                CommandKey::new("assistant-attach"),
                async move {
                    on_tokio(async move {
                        match Assistant::attach(options).await {
                            Ok((assistant, mut events)) => {
                                // Forward assistant events into the runtime.
                                tokio::spawn(async move {
                                    while let Some(event) = events.recv().await {
                                        let Some(handle) = hub.get() else { continue };
                                        if handle.try_send(Msg::Assistant(event)).is_err() {
                                            break;
                                        }
                                    }
                                });
                                Msg::AssistantAttached(Ok(assistant))
                            }
                            Err(e) => Msg::AssistantAttached(Err(e)),
                        }
                    })
                    .await
                },
            ))
        }

        /// Attaching finished.
        pub fn assistant_attached(&mut self, result: Result<Assistant, String>) -> Update<Msg> {
            match result {
                Ok(assistant) => {
                    if matches!(self.assistant.status, Status::Connecting) {
                        self.assistant.status = Status::Ready(assistant.runtime().to_owned());
                    }
                    self.assistant.backend = Some(assistant);
                }
                Err(e) => self.assistant.status = Status::Unavailable(e),
            }
            Update::redraw()
        }

        /// The env changed: point the tools at it.
        pub fn assistant_env_changed(&mut self) {
            if let (Some(backend), Some(env)) = (&self.assistant.backend, self.env_context()) {
                backend.set_env(env);
            }
        }

        /// Run an assistant call; failures become an error toast.
        fn assistant_call<F, Fut>(&mut self, call: F) -> Update<Msg>
        where
            F: FnOnce(Assistant) -> Fut + Send + 'static,
            Fut: std::future::Future<Output = Result<Option<AssistantEvent>, String>>
                + Send
                + 'static,
        {
            let Some(backend) = self.assistant.backend.clone() else {
                let message = match &self.assistant.status {
                    Status::Unavailable(e) | Status::Off(e) => e.clone(),
                    _ => "the assistant is still connecting".to_owned(),
                };
                self.toast(Tone::Warning, message);
                return Update::redraw();
            };
            Update::redraw().with_command(Command::concurrent(async move {
                on_tokio(async move {
                    match call(backend).await {
                        Ok(Some(event)) => Some(Msg::Assistant(event)),
                        Ok(None) => None,
                        Err(e) => Some(Msg::Assistant(AssistantEvent::Error(e))),
                    }
                })
                .await
                .flatten()
            }))
        }

        pub(crate) fn assistant_submit(&mut self, text: String) -> Update<Msg> {
            let context = self.turn_context();
            let model = self.assistant.model_choice();
            self.assistant_call(move |a| async move {
                a.submit(&text, &context, model.as_ref())
                    .await
                    .map(|_| None)
            })
        }

        pub(crate) fn assistant_cancel(&mut self) -> Update<Msg> {
            self.assistant_call(|a| async move { a.cancel_turn().await.map(|()| None) })
        }

        pub(crate) fn assistant_resolve(
            &mut self,
            id: String,
            approve: bool,
            remember: bool,
        ) -> Update<Msg> {
            self.assistant_call(move |a| async move {
                a.resolve_permission(&id, approve, remember)
                    .await
                    .map(|()| None)
            })
        }

        pub(crate) fn assistant_new(&mut self) -> Update<Msg> {
            self.assistant.transcript = None;
            self.assistant.scroll = 0;
            self.assistant_call(|a| async move { a.new_conversation().await.map(|_| None) })
        }

        pub(crate) fn assistant_history(&mut self) -> Update<Msg> {
            // `list_conversations` emits `Conversations` itself.
            self.assistant_call(|a| async move { a.list_conversations().await.map(|_| None) })
        }

        pub(crate) fn assistant_open(&mut self, id: String) -> Update<Msg> {
            if id.is_empty() {
                self.toast(
                    Tone::Info,
                    "Type a conversation id (alt+h lists them), then alt+o",
                );
                return Update::redraw();
            }
            self.assistant_call(move |a| async move {
                let list = a.list_conversations().await?;
                let session = list
                    .iter()
                    .find(|c| c.session_id.starts_with(&id))
                    .map(|c| c.session_id.clone())
                    .ok_or_else(|| format!("no conversation starts with {id}"))?;
                a.open_conversation(&session).await.map(|()| None)
            })
        }
    }
}
