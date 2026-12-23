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

pub mod context;
pub mod tools;

use std::collections::BTreeSet;
use std::path::PathBuf;

use bcode_session_bridge_assistant::{Application, AttachOptions, RuntimeMode};
pub use bcode_session_bridge_assistant::{Attached, NamedExecutable, shutdown_embedded};
use bdag_config_models::{AssistantConfig, BcodeRuntime, PostgresSource};
pub use context::blocks;
pub use tools::{EnvContext, ToolEnv};

/// bdag's application id in Bcode: the origin of its conversations and the
/// namespace of its tools and agent profile.
pub const APP_ID: &str = "bdag";

/// A connection to Bcode with bdag's tools. Cloning shares it.
pub type Assistant = bcode_session_bridge_assistant::Assistant<ToolEnv>;

/// bdag, as Bcode and the model know it: `site` are the user's notes, and
/// `bcode_tools` Bcode's own tools the user allows.
#[must_use]
pub fn application(site: Option<&str>, bcode_tools: Vec<String>) -> Application {
    Application {
        id: APP_ID.to_owned(),
        agent: "ops".to_owned(),
        description: "bdag's Dagster operations assistant: investigates assets, runs, \
                      sensors and backfills, and acts through bdag's confirmations"
            .to_owned(),
        instructions: context::instructions(site, &bcode_tools),
        bcode_tools,
        context_key: "env".to_owned(),
        context_only: false,
        naming_hint: "`--bcode`, BCODE_BIN, or `[assistant] bcode`".to_owned(),
    }
}

const fn mode(runtime: BcodeRuntime) -> RuntimeMode {
    match runtime {
        BcodeRuntime::Auto => RuntimeMode::Auto,
        BcodeRuntime::Installed => RuntimeMode::Installed,
        BcodeRuntime::Embedded => RuntimeMode::Embedded,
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

/// Attach to Bcode with bdag's tools and agent profile. The first event is
/// `Ready`; `Unavailable` arrives when the bridge closes.
///
/// Must run inside a tokio runtime (multi-threaded for the embedded Bcode).
///
/// # Errors
///
/// * Why Bcode could not be attached (not installed, too old, failed to
///   start) or refused bdag's tools, as a message for the panel
pub async fn attach(options: AssistantOptions) -> Result<Attached<ToolEnv>, String> {
    let directory = options
        .directory
        .or_else(|| options.env.source.clone().filter(|d| d.is_dir()));
    let app = application(options.site_instructions.as_deref(), options.bcode_tools);
    let attach = AttachOptions {
        named: options.named,
        remove_env: options.private_env,
        directory,
        ..AttachOptions::default()
    };
    Assistant::attach(app, attach, mode(options.runtime), |host| {
        ToolEnv::new(options.env, host)
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bdag_client::Client;
    use bdag_client::testing::Canned;

    use bcode_session_bridge_assistant::testing::{event, scripted, tool_call};
    use bdag_assistant_models::{AssistantEvent, TurnContext};

    use super::*;

    fn env() -> EnvContext {
        EnvContext {
            name: "local".to_owned(),
            profile: bdag_config_models::default_envs()["local"].clone(),
            client: Client::new(Arc::new(Canned::new())),
            source: None,
        }
    }

    #[test]
    fn the_agent_gets_the_users_notes_and_the_default_tools_of_bcode() {
        let tools = bdag_config_models::AssistantTools::default().names();
        assert!(
            tools.contains(&"filesystem.read".to_owned()),
            "filesystem.read"
        );
        assert!(
            tools.contains(&"filesystem.edit".to_owned()),
            "filesystem.edit"
        );
        assert!(tools.contains(&"shell.run".to_owned()), "shell.run");
        assert!(tools.contains(&"web.fetch".to_owned()), "web.fetch");
        let app = application(Some("Raw tables load hourly."), tools);
        assert!(app.instructions.contains("Raw tables load hourly."));
        assert_eq!((app.id.as_str(), app.agent.as_str()), ("bdag", "ops"));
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
                tool_call("i1", "bdag.read_screen", &serde_json::json!({})),
            ],
            _ => Vec::new(),
        };
        let (bridge, events, requests) = scripted(application(None, Vec::new()), script).await;
        let (assistant, mut received) =
            Assistant::start(bridge, events, PathBuf::from("/w"), |host| {
                ToolEnv::new(env(), host)
            })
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
            .submit("why?", blocks(&context), None, None)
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
            let result = requests
                .lock()
                .unwrap()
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
        let submit = requests
            .lock()
            .unwrap()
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
        let (assistant, mut events) = attach(options).await.expect("attached and registered");
        println!("runtime: {}", assistant.runtime());
        if let Some(AssistantEvent::Ready { models, .. }) = events.recv().await {
            println!("ready with {} models", models.len());
        }
        assistant.close().await;
    }
}
