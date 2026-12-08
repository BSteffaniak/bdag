//! One-line prompts that lead to a write: a job's run config, a sensor's
//! cursor. Submitting turns the answer into an [`AppAction`], which is then
//! previewed and confirmed like every write.

use bdag_assistant_models::AppAction;
use bdag_theme::Tone;
use bmux_tui_runtime::Update;

use crate::field::TextField;
use crate::msg::Msg;
use crate::state::{App, Modal, PromptFor};

impl App {
    /// Ask for the selected sensor's new cursor (prefilled with the current).
    pub(crate) fn prompt_sensor_cursor(&mut self) -> Update<Msg> {
        let Some(sensor) = self
            .selected_instigator()
            .filter(|i| i.kind != bdag_client::models::InstigationType::Schedule)
            .cloned()
        else {
            self.toast(Tone::Info, "Only sensors have a cursor");
            return Update::redraw();
        };
        let mut field = TextField::new("empty clears the cursor");
        if let Some(cursor) = &sensor.cursor {
            field.set(cursor);
        }
        self.modal = Some(Modal::Prompt {
            field,
            purpose: PromptFor::SensorCursor {
                name: sensor.name,
                location: sensor.address.location,
            },
        });
        Update::redraw()
    }

    /// Ask how to configure a job's run.
    pub(crate) fn prompt_launch_job(&mut self, job: String, location: String) -> Update<Msg> {
        self.modal = Some(Modal::Prompt {
            field: TextField::new("default config"),
            purpose: PromptFor::LaunchJob { job, location },
        });
        Update::redraw()
    }

    /// Turn the prompt's answer into its write.
    pub(crate) fn submit_prompt(&mut self) -> Update<Msg> {
        let Some(Modal::Prompt { field, purpose }) = self.modal.as_ref() else {
            return Update::none();
        };
        let answer = field.value().trim().to_owned();
        if let PromptFor::SaveFilter { screen, filter } = purpose.clone() {
            return self.save_filter(screen, &answer, &filter);
        }
        let action = match purpose.clone() {
            PromptFor::LaunchJob { job, location } => {
                match self.launch_config(&job, &location, &answer) {
                    Ok((preset, config)) => AppAction::LaunchJob {
                        job,
                        location: Some(location),
                        preset,
                        config,
                    },
                    Err(e) => {
                        self.toast(Tone::Error, e);
                        return Update::redraw();
                    }
                }
            }
            PromptFor::SensorCursor { name, location } => AppAction::SetSensorCursor {
                name,
                location: Some(location),
                cursor: (!answer.is_empty()).then_some(answer),
            },
            PromptFor::SaveFilter { .. } => return Update::none(),
        };
        self.modal = None;
        self.request_action(action, None)
    }
}

impl App {
    /// A job prompt's answer as `(preset, config)`: empty is the default,
    /// a preset's name that preset, `@path` the YAML in that file, and
    /// anything else the run config itself.
    fn launch_config(
        &self,
        job: &str,
        location: &str,
        answer: &str,
    ) -> Result<(Option<String>, Option<String>), String> {
        if answer.is_empty() {
            return Ok((None, None));
        }
        if let Some(path) = answer.strip_prefix('@') {
            let path = path.trim();
            let expanded = path.strip_prefix("~/").map_or_else(
                || std::path::PathBuf::from(path),
                |rest| {
                    std::env::var_os("HOME").map_or_else(
                        || std::path::PathBuf::from(path),
                        |h| std::path::Path::new(&h).join(rest),
                    )
                },
            );
            return std::fs::read_to_string(&expanded)
                .map(|text| (None, Some(text)))
                .map_err(|e| format!("{path}: {e}"));
        }
        let is_preset = self.jobs.data.iter().flatten().any(|j| {
            j.name == job
                && j.address.location == location
                && j.presets.iter().any(|p| p.name == answer)
        });
        Ok(if is_preset {
            (Some(answer.to_owned()), None)
        } else {
            (None, Some(answer.to_owned()))
        })
    }
}
