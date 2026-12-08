//! One-line prompts that lead to a write: the partition to materialize a
//! selection at, the partitions to backfill, a sensor's cursor. Submitting
//! turns the answer into an [`AppAction`], which is then previewed and
//! confirmed like every write.

use bdag_assistant_models::AppAction;
use bdag_theme::Tone;
use bmux_tui_runtime::Update;

use crate::field::TextField;
use crate::msg::Msg;
use crate::state::{App, Modal, PromptFor};

impl App {
    /// Ask which partitions of the selected asset to backfill, starting
    /// from the partition under the cursor.
    pub(crate) fn prompt_backfill_range(&mut self) -> Update<Msg> {
        let Some(key) = self
            .selected_asset()
            .map(bdag_client::models::AssetKey::to_slash)
        else {
            return Update::none();
        };
        let mut field = TextField::new("first..last, or a,b,c");
        if let Some(p) = self
            .assets
            .partitions
            .data
            .as_ref()
            .and_then(|p| p.get(self.assets.partition_cursor))
        {
            field.set(&format!("{}..", p.key));
        }
        self.modal = Some(Modal::Prompt {
            field,
            purpose: PromptFor::BackfillRange { assets: vec![key] },
        });
        Update::redraw()
    }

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

    /// Turn the prompt's answer into its write.
    pub(crate) fn submit_prompt(&mut self) -> Update<Msg> {
        let Some(Modal::Prompt { field, purpose }) = self.modal.as_ref() else {
            return Update::none();
        };
        let answer = field.value().trim().to_owned();
        let action = match purpose.clone() {
            PromptFor::Materialize { assets } => {
                if answer.is_empty() {
                    return Update::none();
                }
                AppAction::Materialize {
                    assets,
                    partition: Some(answer),
                }
            }
            PromptFor::BackfillRange { assets } => {
                let known: Vec<String> = self
                    .assets
                    .partitions
                    .data
                    .iter()
                    .flatten()
                    .map(|p| p.key.clone())
                    .collect();
                match partition_selection(&answer, &known) {
                    Ok(partitions) => AppAction::Backfill { assets, partitions },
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
        };
        self.modal = None;
        self.request_action(action, None)
    }
}

/// The partitions `text` names among `known` (in their order): `a..b` is
/// every key from `a` through `b`, `a,b,c` lists keys.
///
/// # Errors
///
/// A message naming an unknown key, an empty answer, or a reversed range.
pub fn partition_selection(text: &str, known: &[String]) -> Result<Vec<String>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Name a partition range or keys".to_owned());
    }
    let position = |key: &str| {
        known
            .iter()
            .position(|k| k == key)
            .ok_or_else(|| format!("No partition `{key}`"))
    };
    if let Some((from, to)) = text.split_once("..") {
        let (from, to) = (from.trim(), to.trim());
        let start = if from.is_empty() { 0 } else { position(from)? };
        let end = if to.is_empty() {
            known.len().checked_sub(1).ok_or("No partitions loaded")?
        } else {
            position(to)?
        };
        if start > end {
            return Err(format!("`{from}` comes after `{to}`"));
        }
        return Ok(known[start..=end].to_vec());
    }
    text.split(',')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(|k| position(k).map(|_| k.to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::partition_selection;

    #[test]
    fn ranges_and_lists_resolve_against_the_known_keys() {
        let known: Vec<String> = ["2026-12-01", "2026-12-02", "2026-12-03", "2026-12-04"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(
            partition_selection("2026-12-02..2026-12-03", &known).unwrap(),
            ["2026-12-02", "2026-12-03"]
        );
        assert_eq!(
            partition_selection("2026-12-03..", &known).unwrap().len(),
            2
        );
        assert_eq!(
            partition_selection("..2026-12-01", &known).unwrap().len(),
            1
        );
        assert_eq!(
            partition_selection("2026-12-04, 2026-12-01", &known).unwrap(),
            ["2026-12-04", "2026-12-01"]
        );
        assert!(partition_selection("2026-12-04..2026-12-01", &known).is_err());
        assert!(partition_selection("2027-01-01", &known).is_err());
        assert!(partition_selection("", &known).is_err());
    }
}
