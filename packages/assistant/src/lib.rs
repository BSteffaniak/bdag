#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! bdag's assistant: conversations are Bcode sessions (installed or
//! embedded, through Bcode's session bridge) running the `bdag.ops` agent,
//! with bdag's Dagster tools (`bdag.*`).
//!
//! The app talks to it through [`Assistant`] (cheap to clone) and the
//! [`AssistantEvent`]s it receives: snapshots of the open conversation as
//! [`Transcript`](bdag_assistant_models::Transcript)s, and
//! [`HostRequest`](bdag_assistant_models::HostRequest)s from tools that need
//! the screen or a confirmed write.

pub mod bridge;
pub mod context;
pub mod tools;
pub mod transcript;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};

pub use bcode_session_bridge::models as bridge_models;
use bdag_assistant_models::{AssistantEvent, ConversationSummary, ModelChoice, TurnContext};
use bdag_config_models::{AssistantConfig, BcodeRuntime, PostgresSource};
use tokio::sync::mpsc;

#[cfg(feature = "embedded-bcode")]
pub use bcode_session_bridge_embedded::DAEMON_THREAD_PREFIX;
pub use bridge::{
    APP_ID, ActiveRuntime, AttachError, AttachOptions, Attached, NamedExecutable, PROFILE_ID,
    embedded_available, shutdown_embedded,
};
pub use tools::{EnvContext, ToolEnv};

/// Errors from the assistant.
#[derive(Debug, thiserror::Error)]
pub enum AssistantError {
    /// Bcode refused or the bridge is gone.
    #[error("{message}")]
    Bcode {
        /// Bcode's stable code, or `bridge` for transport failures.
        code: String,
        /// What went wrong.
        message: String,
    },
}

impl From<bcode_session_bridge::BridgeClientError> for AssistantError {
    fn from(error: bcode_session_bridge::BridgeClientError) -> Self {
        Self::Bcode {
            code: error.code().unwrap_or("bridge").to_owned(),
            message: error.to_string(),
        }
    }
}

/// Environment variables that hold database secrets, withheld from Bcode.
///
/// That keeps them from every shell Bcode runs: password variables,
/// `PGPASSWORD`, password variables with each source's prefix, and URL
/// variables, among the process's variables.
#[must_use]
pub fn private_env(sources: &[&PostgresSource]) -> BTreeSet<String> {
    let names: Vec<String> = std::env::vars_os()
        .filter_map(|(name, _)| name.into_string().ok())
        .collect();
    let mut out = bdag_ops::postgres::secret_env_names(None, names.iter().map(String::as_str));
    for source in sources {
        out.extend(bdag_ops::postgres::secret_env_names(
            Some(source),
            names.iter().map(String::as_str),
        ));
    }
    out
}

/// How to start the assistant.
#[derive(Debug, Clone)]
pub struct AssistantOptions {
    /// Which Bcode.
    pub runtime: BcodeRuntime,
    /// The installed Bcode named by `--bcode` and `[assistant] bcode`.
    pub named: NamedExecutable,
    /// Variables withheld from Bcode (see [`private_env`]).
    pub private_env: BTreeSet<String>,
    /// The env tools start in.
    pub env: EnvContext,
    /// The conversations' working directory: the source checkout when
    /// `None` and known, else the current directory.
    pub directory: Option<PathBuf>,
    /// Deployment notes for the agent profile (`[assistant] instructions`
    /// and `instructions_file`).
    pub site_instructions: Option<String>,
    /// Bcode's own tools the profile adds (`[assistant.tools]`).
    pub bcode_tools: Vec<String>,
}

impl AssistantOptions {
    /// Options from bdag's `[assistant]` config, the `--bcode` flag, and the
    /// starting env. Secrets of the env's Postgres source are withheld.
    #[must_use]
    pub fn new(config: &AssistantConfig, bcode_flag: Option<PathBuf>, env: EnvContext) -> Self {
        let sources: Vec<&PostgresSource> = env.profile.postgres.iter().collect();
        Self {
            runtime: config.runtime,
            named: NamedExecutable {
                flag: bcode_flag,
                configured: config.bcode.as_deref().map(expand_home),
            },
            private_env: private_env(&sources),
            directory: None,
            site_instructions: site_instructions(config),
            bcode_tools: config.tools.names(),
            env,
        }
    }
}

/// `~/x` → `$HOME/x`.
/// `instructions` followed by the contents of `instructions_file`.
fn site_instructions(config: &AssistantConfig) -> Option<String> {
    let mut parts: Vec<String> = config.instructions.iter().cloned().collect();
    if let Some(file) = &config.instructions_file {
        let path = expand_home(file);
        match std::fs::read_to_string(&path) {
            Ok(text) => parts.push(text),
            Err(e) => log::warn!("assistant: cannot read {}: {e}", path.display()),
        }
    }
    let text = parts.join("\n\n");
    (!text.trim().is_empty()).then_some(text)
}

fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

#[derive(Debug, Default)]
struct State {
    session_id: Option<String>,
    observation: Option<String>,
}

#[derive(Debug)]
struct Inner {
    bridge: Attached,
    tools: ToolEnv,
    events: mpsc::UnboundedSender<AssistantEvent>,
    state: Mutex<State>,
    directory: PathBuf,
    runtime: String,
}

/// A connection to Bcode with bdag's tools. Cloning shares it.
#[derive(Debug, Clone)]
pub struct Assistant {
    inner: Arc<Inner>,
}

impl Assistant {
    /// Attach to Bcode, register bdag's tools and profile, and start
    /// serving. The first event is [`AssistantEvent::Ready`]; later ones
    /// carry transcripts of the open conversation, tools' host requests,
    /// and [`AssistantEvent::Unavailable`] when the bridge closes.
    ///
    /// Must run inside a tokio runtime (multi-threaded for the embedded
    /// Bcode).
    ///
    /// # Errors
    ///
    /// * Why Bcode could not be attached (not installed, too old, failed to
    ///   start) or refused bdag's tools, as a message for the panel
    pub async fn attach(
        options: AssistantOptions,
    ) -> Result<(Self, mpsc::UnboundedReceiver<AssistantEvent>), String> {
        let directory = options
            .directory
            .clone()
            .or_else(|| options.env.source.clone().filter(|d| d.is_dir()))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"));
        let attach_options = AttachOptions {
            named: options.named,
            remove_env: options.private_env,
            directory: Some(directory.clone()),
            ..AttachOptions::default()
        };
        let (bridge, bridge_events) = bridge::attach(attach_options, options.runtime)
            .await
            .map_err(|error| error.to_string())?;
        let bridge = bridge
            .with_site_instructions(options.site_instructions)
            .with_bcode_tools(options.bcode_tools);
        Self::start(bridge, bridge_events, options.env, directory).await
    }

    /// Serve over an already attached bridge (one bdag connected itself, or
    /// a scripted one in tests).
    ///
    /// # Errors
    ///
    /// * Why Bcode refused bdag's tools
    pub async fn start(
        bridge: Attached,
        bridge_events: bcode_session_bridge::BridgeEvents,
        env: EnvContext,
        directory: PathBuf,
    ) -> Result<(Self, mpsc::UnboundedReceiver<AssistantEvent>), String> {
        bridge.register().await.map_err(|error| error.to_string())?;
        let models = bridge.models().await.unwrap_or_else(|error| {
            log::warn!("assistant: could not list models: {error}");
            Vec::new()
        });
        let (events, receiver) = mpsc::unbounded_channel();
        let runtime = runtime_label(&bridge);
        let tools = ToolEnv::new(env, events.clone());
        let inner = Arc::new(Inner {
            bridge: bridge.clone(),
            tools: tools.clone(),
            events: events.clone(),
            state: Mutex::new(State::default()),
            directory,
            runtime: runtime.clone(),
        });
        let (served, served_events) = mpsc::unbounded_channel();
        tokio::spawn(async move { bridge.serve(bridge_events, tools, served).await });
        tokio::spawn(pump(Arc::downgrade(&inner), served_events));
        let _ = events.send(AssistantEvent::Ready { runtime, models });
        Ok((Self { inner }, receiver))
    }

    /// Which Bcode serves (`embedded · bcode 1.2.3`).
    #[must_use]
    pub fn runtime(&self) -> &str {
        &self.inner.runtime
    }

    /// The conversations' working directory.
    #[must_use]
    pub fn directory(&self) -> &std::path::Path {
        &self.inner.directory
    }

    /// The open conversation, if any.
    #[must_use]
    pub fn session_id(&self) -> Option<String> {
        lock(&self.inner.state).session_id.clone()
    }

    /// The user's saved asset filters (label to selection), for `@label`.
    pub fn set_filters(&self, filters: std::collections::BTreeMap<String, String>) {
        self.inner.tools.set_filters(filters);
    }

    /// Point the tools at another env (the user switched in the app).
    pub fn set_env(&self, env: EnvContext) {
        self.inner.tools.set_env(env);
    }

    /// Start a new conversation in the current env and observe it.
    ///
    /// # Errors
    ///
    /// * Bcode's message when it refuses or the bridge is gone
    pub async fn new_conversation(&self) -> Result<String, String> {
        let env = self.inner.tools.env();
        let session = self
            .inner
            .bridge
            .create_conversation(Some(&env.name), &self.inner.directory)
            .await
            .map_err(|e| e.to_string())?;
        self.observe(&session.id).await?;
        Ok(session.id)
    }

    /// Open a saved conversation (claiming it for bdag's tools) and observe
    /// it.
    ///
    /// # Errors
    ///
    /// * Bcode's message when the session or the bridge is gone
    pub async fn open_conversation(&self, session_id: &str) -> Result<(), String> {
        self.inner
            .bridge
            .claim(session_id)
            .await
            .map_err(|e| e.to_string())?;
        self.observe(session_id).await
    }

    async fn observe(&self, session_id: &str) -> Result<(), String> {
        let previous = {
            let mut state = lock(&self.inner.state);
            state.session_id = Some(session_id.to_owned());
            state.observation.take()
        };
        if let Some(previous) = previous {
            let _ = self.inner.bridge.stop_observing(&previous).await;
        }
        let observation = self
            .inner
            .bridge
            .observe(session_id)
            .await
            .map_err(|e| e.to_string())?;
        {
            let mut state = lock(&self.inner.state);
            if state.session_id.as_deref() == Some(session_id) {
                state.observation = Some(observation);
            }
        }
        Ok(())
    }

    /// bdag's saved conversations, newest first; also sent as
    /// [`AssistantEvent::Conversations`].
    ///
    /// # Errors
    ///
    /// * Bcode's message when listing fails
    pub async fn list_conversations(&self) -> Result<Vec<ConversationSummary>, String> {
        let list = self
            .inner
            .bridge
            .list_conversations()
            .await
            .map_err(|e| e.to_string())?;
        let _ = self
            .inner
            .events
            .send(AssistantEvent::Conversations(list.clone()));
        Ok(list)
    }

    /// Send a message (starting a conversation when none is open) with the
    /// screen and focus as context, with `model` and reasoning `effort`
    /// (Bcode's defaults when `None`). Returns the turn id.
    ///
    /// # Errors
    ///
    /// * Bcode's message when it refuses the turn or the bridge is gone
    pub async fn submit(
        &self,
        text: &str,
        context: &TurnContext,
        model: Option<&ModelChoice>,
        effort: Option<&str>,
    ) -> Result<String, String> {
        let session_id = match self.session_id() {
            Some(id) => id,
            None => self.new_conversation().await?,
        };
        self.inner
            .bridge
            .submit(&session_id, text, context::blocks(context), model, effort)
            .await
            .map_err(|e| e.to_string())
    }

    /// Delete a saved conversation (closing it when it is open), then send
    /// the remaining ones as [`AssistantEvent::Conversations`].
    ///
    /// # Errors
    ///
    /// * Bcode's message when it refuses or the bridge is gone
    pub async fn delete_conversation(&self, session_id: &str) -> Result<(), String> {
        let observation = {
            let mut state = lock(&self.inner.state);
            if state.session_id.as_deref() == Some(session_id) {
                state.session_id = None;
                state.observation.take()
            } else {
                None
            }
        };
        if let Some(observation) = observation {
            let _ = self.inner.bridge.stop_observing(&observation).await;
        }
        self.inner
            .bridge
            .delete(session_id)
            .await
            .map_err(|e| e.to_string())?;
        self.list_conversations().await.map(|_| ())
    }

    /// Cancel the open conversation's running turn.
    ///
    /// # Errors
    ///
    /// * When no conversation is open, or Bcode refuses
    pub async fn cancel_turn(&self) -> Result<(), String> {
        let session_id = self.require_session()?;
        self.inner
            .bridge
            .cancel_turn(&session_id)
            .await
            .map_err(|e| e.to_string())
    }

    /// Answer a Bcode permission prompt; `remember` stores the answer as a
    /// Bcode rule ("always"/"never").
    ///
    /// # Errors
    ///
    /// * When it was already answered or the bridge is gone
    pub async fn resolve_permission(
        &self,
        request_id: &str,
        approve: bool,
        remember: bool,
    ) -> Result<(), String> {
        self.inner
            .bridge
            .resolve_permission(request_id, approve, remember)
            .await
            .map_err(|e| e.to_string())
    }

    /// The argv that opens the open conversation in `bcode tui`.
    ///
    /// # Errors
    ///
    /// * When no conversation is open, or the bridge is gone
    pub async fn open_command(&self) -> Result<Vec<String>, String> {
        let session_id = self.require_session()?;
        self.inner
            .bridge
            .open_command(&session_id)
            .await
            .map_err(|e| e.to_string())
    }

    /// The models Bcode offers now.
    ///
    /// # Errors
    ///
    /// * When the bridge is gone
    pub async fn models(&self) -> Result<Vec<ModelChoice>, String> {
        self.inner.bridge.models().await.map_err(|e| e.to_string())
    }

    /// Close the bridge (running turns go on in Bcode).
    pub async fn close(&self) {
        self.inner.bridge.close().await;
    }

    fn require_session(&self) -> Result<String, String> {
        self.session_id()
            .ok_or_else(|| "no conversation is open".to_owned())
    }
}

fn runtime_label(bridge: &Attached) -> String {
    let runtime = match bridge.runtime() {
        ActiveRuntime::Embedded => "embedded".to_owned(),
        ActiveRuntime::Installed { executable } => format!("installed ({})", executable.display()),
        ActiveRuntime::External => "external".to_owned(),
    };
    format!("{runtime} · bcode {}", bridge.hello().bcode_version)
}

/// Turn bridge reports into app events.
async fn pump(inner: Weak<Inner>, mut served: mpsc::UnboundedReceiver<bridge::Served>) {
    while let Some(event) = served.recv().await {
        let Some(inner) = inner.upgrade() else {
            return;
        };
        let assistant = Assistant { inner };
        let event = match event {
            bridge::Served::Observation { view, .. } => {
                if assistant.session_id().as_deref() != Some(view.session_id.as_str()) {
                    continue;
                }
                AssistantEvent::Transcript(transcript::project(&view))
            }
            bridge::Served::ObservationEnded {
                observation_id,
                reason,
            } => {
                let current = {
                    let state = lock(&assistant.inner.state);
                    (state.observation.as_deref() == Some(observation_id.as_str()))
                        .then(|| state.session_id.clone())
                        .flatten()
                };
                let Some(session_id) = current else { continue };
                // Observe again in the background; the bridge keeps serving.
                let again = assistant;
                tokio::spawn(async move {
                    if let Err(error) = again.observe(&session_id).await {
                        let _ = again.inner.events.send(AssistantEvent::Error(format!(
                            "lost the conversation ({reason}) and could not reopen it: {error}"
                        )));
                    }
                });
                continue;
            }
            bridge::Served::Reattached(Ok(())) => continue,
            bridge::Served::Reattached(Err(error)) => AssistantEvent::Error(format!(
                "Bcode restarted and bdag's tools could not be registered again: {error}"
            )),
            bridge::Served::ClaimLost { session_id } => AssistantEvent::ClaimLost(session_id),
            bridge::Served::Closed => {
                AssistantEvent::Unavailable("Bcode's session bridge closed".to_owned())
            }
        };
        if assistant.inner.events.send(event).is_err() {
            return;
        }
    }
}

/// Lock `mutex`, ignoring poisoning (the data are plain values).
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bdag_client::Client;
    use bdag_client::testing::Canned;

    use super::*;
    use crate::bridge::tests::scripted;

    fn env() -> EnvContext {
        EnvContext {
            name: "local".to_owned(),
            profile: bdag_config_models::default_envs()["local"].clone(),
            client: Client::new(Arc::new(Canned::new())),
            source: None,
        }
    }

    fn event(event: &serde_json::Value) -> serde_json::Value {
        serde_json::json!({"frame": "event", "event": event})
    }

    #[tokio::test]
    async fn a_conversation_streams_transcripts_and_answers_tools() {
        // When the turn is submitted, Bcode sends a snapshot of the new
        // session and asks bdag's `read_screen` tool.
        let script = |op: &str, _: usize| match op {
            "submit" => vec![
                event(&serde_json::json!({
                    "event": "observation",
                    "observation_id": "o1",
                    "sequence": 1,
                    "view": {
                        "session_id": "new",
                        "items": [{"id": "1", "kind": "user", "text": "why?"}],
                        "turn_active": true,
                        "client_count": 1,
                        "usage": {"tokens": 1}
                    }
                })),
                event(&serde_json::json!({
                    "event": "tool_invoke",
                    "invocation_id": "i1",
                    "session_id": "new",
                    "tool_call_id": "c1",
                    "tool_name": "bdag.read_screen",
                    "arguments_json": "{}",
                    "deadline_ms": 10000
                })),
            ],
            _ => Vec::new(),
        };
        let (bridge, events, requests) = scripted(script).await;
        let (assistant, mut received) =
            Assistant::start(bridge, events, env(), PathBuf::from("/w"))
                .await
                .unwrap();
        let Some(AssistantEvent::Ready { runtime, models }) = received.recv().await else {
            panic!("expected Ready");
        };
        assert!(runtime.contains("bcode test"), "{runtime}");
        assert_eq!(models.len(), 1);

        let context = TurnContext {
            focus: Some("an error".to_owned()),
            ..TurnContext::default()
        };
        assistant
            .submit("why?", &context, None, None)
            .await
            .unwrap();
        assert_eq!(assistant.session_id().as_deref(), Some("new"));

        let mut transcript = None;
        let mut answered = false;
        while transcript.is_none() || !answered {
            match tokio::time::timeout(std::time::Duration::from_secs(10), received.recv())
                .await
                .expect("events arrive")
                .expect("channel open")
            {
                AssistantEvent::Transcript(t) => transcript = Some(t),
                AssistantEvent::Host(request) => {
                    assert_eq!(request.query, bdag_assistant_models::HostQuery::Screen);
                    let _ = request.reply.send(Ok(serde_json::json!({"env": "dev"})));
                    answered = true;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(transcript.unwrap().session_id, "new");

        // The tool result reaches Bcode.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let result = lock(&requests)
                .iter()
                .find(|r| r["op"] == "tool_result")
                .cloned();
            if let Some(result) = result {
                assert_eq!(result["invocation_id"], "i1");
                assert!(result.to_string().contains("dev"), "{result}");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "no tool result");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        // The submit carried both context blocks.
        let submit = lock(&requests)
            .iter()
            .find(|r| r["op"] == "submit")
            .cloned()
            .unwrap();
        assert_eq!(submit["context"].as_array().unwrap().len(), 2);
        assert_eq!(submit["context"][1]["request_only"], true);
    }

    #[test]
    fn secrets_are_withheld() {
        let source = PostgresSource::Env {
            prefix: "APP_DB_".to_owned(),
            suffix: "_STAGING".to_owned(),
        };
        let names = private_env(&[&source]);
        for name in ["APP_DB_PASSWORD", "APP_DB_PASSWORD_STAGING", "PGPASSWORD"] {
            assert!(names.contains(name), "{name}");
        }
        let options = AssistantOptions::new(
            &AssistantConfig {
                bcode: Some("~/bin/bcode".to_owned()),
                ..AssistantConfig::default()
            },
            None,
            env(),
        );
        assert!(options.private_env.contains("PGPASSWORD"));
        assert!(
            options
                .named
                .configured
                .is_some_and(|p| p.ends_with("bin/bcode") && !p.starts_with("~"))
                || std::env::var_os("HOME").is_none()
        );
    }

    /// Bcode accepts bdag's profile with its own tools added:
    /// `BDAG_PREVIEW_ENV=<env> cargo test -p bdag_assistant --features embedded-bcode,openai live_attach -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "starts a Bcode and needs a reachable env"]
    async fn live_attach_registers_bcode_tools() {
        let loaded = bdag_config::load().expect("config");
        let name = std::env::var("BDAG_PREVIEW_ENV").ok();
        let (env_name, profile) = loaded.env(name.as_deref()).expect("env");
        let client = bdag_client::Client::for_env(&profile).expect("client");
        let options = AssistantOptions::new(
            &loaded.config.assistant,
            None,
            EnvContext {
                name: env_name,
                profile,
                client,
                source: bdag_config::source_path(&loaded.config),
            },
        );
        println!("bcode tools: {:?}", options.bcode_tools);
        let (assistant, mut events) = Assistant::attach(options)
            .await
            .expect("attached and registered");
        println!("runtime: {}", assistant.runtime());
        if let Some(AssistantEvent::Ready { models, .. }) = events.recv().await {
            println!("ready with {} models", models.len());
        }
        assistant.close().await;
    }
}
