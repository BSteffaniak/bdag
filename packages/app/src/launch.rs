//! The launch dialog, where partitioned assets are materialized.
//!
//! Choose partitions (presets, a status strip, lists, typed ranges), tags,
//! run config and options, preview what will run, then launch a run or an
//! asset backfill through the usual confirm step.
//!
//! The selection's partition data is loaded when the dialog opens. When the
//! partitioned assets use different schemes, the choice is made for the
//! most upstream ones (the anchor) and Dagster derives the partitions of
//! the rest through their partition mappings.

use std::collections::{BTreeMap, BTreeSet};

use bdag_assistant_models::{AppAction, KeyRange};
use bdag_client::models::partition_pick::{
    PartitionKind, PartitionSpace, Pick, Preset, StateCounts, Wire, parse_choice, suggest,
};
use bdag_client::models::{AssetKey, PartitionState};
use bdag_graph::{AssetGraph, Direction};
use bdag_theme::Tone;
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::Update;

use crate::field::TextField;
use crate::keymap::Action;
use crate::msg::Msg;
use crate::state::{App, Modal};

/// A part of the dialog that has the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    /// The preset chips.
    Presets,
    /// A dimension's key list (0: the first or only, 1: the second).
    List(usize),
    /// The typed choice (or a new dynamic key).
    Choice,
    /// Tags (`key=value, …`).
    Tags,
    /// Run config.
    Config,
    /// The backfill's title.
    Title,
    /// "Only failed and missing within the selection".
    OnlyFailedOrMissing,
    /// "Always launch a backfill".
    ForceBackfill,
    /// The buttons.
    Buttons,
}

/// A button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// Show or hide the per-asset preview.
    Preview,
    /// Close.
    Cancel,
    /// Launch.
    Launch,
}

impl Button {
    /// Every button, in order.
    pub const ALL: [Self; 3] = [Self::Preview, Self::Cancel, Self::Launch];
}

/// Something clickable in the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// A preset chip.
    Preset(Preset),
    /// A status strip cell: the first partition it covers, and how many.
    Strip(usize, usize),
    /// A dimension's key (dimension, key position).
    Row(usize, usize),
    /// A section's row (focus it; text sections start editing).
    Section(Section),
    /// A button.
    Button(Button),
    /// "Add a partition" (dynamic).
    AddKey,
    /// Load the partitions again after an error.
    Retry,
}

/// What the loaded partition data means for this selection.
#[derive(Debug, Clone)]
pub struct Plan {
    /// The scheme the choice is made in, with each key's worst state across
    /// the assets that use it.
    pub anchor: PartitionSpace,
    /// Assets using the anchor's scheme.
    pub anchored: Vec<String>,
    /// Partitioned assets with other schemes (derived downstream).
    pub derived: Vec<String>,
    /// Unpartitioned assets (run once).
    pub unpartitioned: Vec<String>,
    /// Each partitioned asset's own space.
    pub spaces: Vec<PartitionSpace>,
    /// More schemes among the most upstream assets: each gets its own
    /// backfill, with the same preset applied to its own partitions.
    pub others: Vec<SchemeGroup>,
}

/// Assets launched together in a scheme other than the main one.
#[derive(Debug, Clone)]
pub struct SchemeGroup {
    /// The scheme, with each key's worst state across its assets.
    pub anchor: PartitionSpace,
    /// Its partitioned assets (the scheme's own, then derived ones).
    pub assets: Vec<String>,
}

impl Plan {
    /// How many partitions a preset chooses across every scheme.
    #[must_use]
    pub fn preset_count(&self, pick: &Pick) -> usize {
        pick.positions(&self.anchor).len()
            + self
                .others
                .iter()
                .map(|g| pick.positions(&g.anchor).len())
                .sum::<usize>()
    }
}

/// The dialog.
#[derive(Debug)]
pub struct Launch {
    /// The selection (slash keys).
    pub assets: Vec<String>,
    /// The load in flight (answers to older ones are ignored).
    pub request: u64,
    /// The plan once loaded, or why it could not be made.
    pub plan: Option<Result<Plan, String>>,
    /// The partition choice.
    pub pick: Pick,
    /// What has the keyboard.
    pub focus: Section,
    /// The highlighted preset.
    pub preset_cursor: usize,
    /// Each dimension's list (cursor and scroll).
    pub lists: [UniformListState; 2],
    /// Where a shift-extended range started (first dimension).
    pub mark: Option<usize>,
    /// The typed choice, applied to the focused dimension.
    pub choice: TextField,
    /// The dimension the typed choice applies to.
    pub choice_dim: usize,
    /// The typed text is a new dynamic partition key.
    pub adding: bool,
    /// Why the typed choice did not apply.
    pub error: Option<String>,
    /// Tags.
    pub tags: TextField,
    /// Run config (empty, `@file.yaml`, or YAML).
    pub config: TextField,
    /// The backfill's title.
    pub title: TextField,
    /// Always launch a backfill, even for one partition.
    pub force_backfill: bool,
    /// Show the per-asset preview instead of the lists.
    pub preview: bool,
    /// Keys to select once the data is (re)loaded.
    pub select_after_load: Vec<String>,
    /// Inclusive key ranges to select once the data is loaded.
    pub ranges_after_load: Vec<(String, String)>,
    /// The assistant is waiting for the outcome.
    pub reply: Option<crate::msg::Reply>,
}

impl Launch {
    fn new(assets: Vec<String>, request: u64) -> Self {
        Self {
            assets,
            request,
            plan: None,
            pick: Pick::default(),
            focus: Section::Presets,
            preset_cursor: 0,
            lists: [UniformListState::default(), UniformListState::default()],
            mark: None,
            choice: TextField::new("2026-11-01..2026-11-30, last 7, a prefix, or keys"),
            choice_dim: 0,
            adding: false,
            error: None,
            tags: TextField::new("key=value, key=value"),
            config: TextField::new("empty for the default, @config.yaml, or YAML"),
            title: TextField::new("optional"),
            force_backfill: false,
            preview: false,
            select_after_load: Vec::new(),
            ranges_after_load: Vec::new(),
            reply: None,
        }
    }

    /// The loaded plan.
    #[must_use]
    pub fn plan(&self) -> Option<&Plan> {
        self.plan.as_ref().and_then(|p| p.as_ref().ok())
    }

    /// The chosen partitions, as positions in the anchor's space.
    #[must_use]
    pub fn positions(&self) -> Vec<usize> {
        self.plan()
            .map_or_default(|plan| self.pick.positions(&plan.anchor))
    }

    /// The chosen partitions' states.
    #[must_use]
    pub fn counts(&self) -> StateCounts {
        self.plan()
            .map_or_default(|plan| plan.anchor.counts(&self.positions()))
    }

    /// The sections in keyboard order, for what is loaded.
    #[must_use]
    pub fn sections(&self) -> Vec<Section> {
        let mut out = vec![Section::Presets];
        if let Some(plan) = self.plan() {
            out.push(Section::List(0));
            if plan.anchor.dimensions.len() == 2 {
                out.push(Section::List(1));
            }
            out.push(Section::Choice);
        }
        out.extend([
            Section::Tags,
            Section::Config,
            Section::Title,
            Section::OnlyFailedOrMissing,
            Section::ForceBackfill,
            Section::Buttons,
        ]);
        out
    }

    /// Whether a text box has the keyboard.
    #[must_use]
    pub const fn typing(&self) -> bool {
        matches!(
            self.focus,
            Section::Choice | Section::Tags | Section::Config | Section::Title
        )
    }

    /// The text box with the keyboard.
    pub const fn field(&mut self) -> Option<&mut TextField> {
        match self.focus {
            Section::Choice => Some(&mut self.choice),
            Section::Tags => Some(&mut self.tags),
            Section::Config => Some(&mut self.config),
            Section::Title => Some(&mut self.title),
            _ => None,
        }
    }

    /// The keys of dimension `dim` of the anchor.
    fn keys(&self, dim: usize) -> Vec<String> {
        self.plan()
            .and_then(|p| p.anchor.dimensions.get(dim))
            .map_or_default(|d| d.keys.clone())
    }

    /// Key suggestions for the typed choice.
    #[must_use]
    pub fn suggestions(&self) -> Vec<String> {
        if self.adding || self.focus != Section::Choice {
            return Vec::new();
        }
        suggest(self.choice.value(), &self.keys(self.choice_dim), 6)
    }

    /// Whether dimension `dim` takes new keys.
    #[must_use]
    pub fn dynamic_set(&self, dim: usize) -> Option<String> {
        self.plan()
            .and_then(|p| p.anchor.dimensions.get(dim))
            .filter(|d| d.kind == PartitionKind::Dynamic)
            .and_then(|d| d.dynamic_set.clone())
    }

    /// Which keys of dimension `dim` the current choice touches, and
    /// whether each is fully chosen (for the lists' checkboxes):
    /// `Some(true)` all, `Some(false)` some, `None` none.
    #[must_use]
    pub fn checks(&self, dim: usize) -> Vec<Option<bool>> {
        let Some(plan) = self.plan() else {
            return Vec::new();
        };
        let space = &plan.anchor;
        let n = space.dimensions.get(dim).map_or(0, |d| d.keys.len());
        let width = if space.dimensions.len() == 2 {
            space.dimensions[1].keys.len().max(1)
        } else {
            1
        };
        let per_key = if space.dimensions.len() == 2 {
            if dim == 0 {
                width
            } else {
                space.dimensions[0].keys.len()
            }
        } else {
            1
        };
        let mut chosen = vec![0usize; n];
        for p in self.positions() {
            let key = if dim == 0 { p / width } else { p % width };
            if let Some(c) = chosen.get_mut(key) {
                *c += 1;
            }
        }
        chosen
            .into_iter()
            .map(|c| match c {
                0 => None,
                c if c >= per_key => Some(true),
                _ => Some(false),
            })
            .collect()
    }

    /// Switch to a custom choice that starts from what is chosen now.
    fn customize(&mut self) {
        if self.pick.preset == Preset::Custom {
            return;
        }
        let Some(plan) = self.plan() else {
            return;
        };
        let space = &plan.anchor;
        let width = if space.dimensions.len() == 2 {
            space.dimensions[1].keys.len().max(1)
        } else {
            1
        };
        let positions = self.pick.positions(space);
        self.pick.primary = positions.iter().map(|p| p / width).collect();
        self.pick.secondary = if width > 1 {
            positions.iter().map(|p| p % width).collect()
        } else {
            BTreeSet::new()
        };
        self.pick.preset = Preset::Custom;
        self.preset_cursor = Preset::ALL.len() - 1;
    }

    /// The chosen keys of dimension `dim` in a custom choice.
    const fn chosen_mut(&mut self, dim: usize) -> &mut BTreeSet<usize> {
        if dim == 0 {
            &mut self.pick.primary
        } else {
            &mut self.pick.secondary
        }
    }

    /// Toggle key `index` of dimension `dim`.
    pub fn toggle(&mut self, dim: usize, index: usize) {
        self.customize();
        // The second dimension starts out as "all of them".
        if dim == 1 && self.pick.secondary.is_empty() {
            self.pick.secondary = (0..self.keys(1).len()).collect();
        }
        let set = self.chosen_mut(dim);
        if !set.remove(&index) {
            set.insert(index);
        }
        self.mark = Some(index);
    }

    /// Choose keys `from..=to` of the first dimension (a dragged or
    /// shift-extended range), keeping the rest of the choice.
    pub fn choose_range(&mut self, from: usize, to: usize) {
        self.customize();
        let (a, b) = if from <= to { (from, to) } else { (to, from) };
        self.pick.primary.extend(a..=b);
    }

    /// Use a preset.
    pub fn use_preset(&mut self, preset: Preset) {
        self.use_or_customize(preset);
        self.preset_cursor = Preset::ALL.iter().position(|p| *p == preset).unwrap_or(0);
    }

    fn use_or_customize(&mut self, preset: Preset) {
        if preset == Preset::Custom {
            self.customize();
        } else {
            self.pick.preset = preset;
        }
    }

    /// Apply the typed choice to its dimension.
    ///
    /// # Errors
    ///
    /// Why the text names no partitions.
    pub fn apply_choice(&mut self) -> Result<(), String> {
        let keys = self.keys(self.choice_dim);
        let chosen = parse_choice(self.choice.value(), &keys)?;
        self.customize();
        if self.choice_dim == 1 {
            self.pick.secondary = chosen;
        } else {
            self.pick.primary = chosen;
        }
        Ok(())
    }

    /// Select `keys` (of the first dimension) after a reload.
    fn select_keys(&mut self, keys: &[String]) {
        let all = self.keys(0);
        let found: Vec<usize> = keys
            .iter()
            .filter_map(|k| all.iter().position(|a| a == k))
            .collect();
        if found.is_empty() {
            return;
        }
        self.customize();
        self.pick.primary.extend(found.iter().copied());
        if let Some(first) = found.first() {
            self.lists[0].selected = *first;
        }
    }

    /// How the launch will go, for the summary line.
    ///
    /// # Errors
    ///
    /// Why it cannot launch yet (loading, nothing chosen).
    pub fn outcome(&self, app: &App) -> Result<Outcome, String> {
        let plan = self.plan().ok_or("loading the partitions…")?;
        if !plan.others.is_empty() {
            if self.pick.preset == Preset::Custom {
                return Err(format!(
                    "partitioned {} ways: choose a preset (keys can't span schemes), or launch \
                     them separately",
                    plan.others.len() + 1
                ));
            }
            let partitions = plan.preset_count(&self.pick);
            if partitions == 0 {
                return Err("no partitions chosen".to_owned());
            }
            let runs_of = |anchor: &PartitionSpace, assets: &[String]| {
                let n = self.pick.positions(anchor).len();
                plan.spaces
                    .iter()
                    .filter(|s| assets.contains(&s.asset.to_slash()))
                    .map(|s| s.runs(n))
                    .max()
                    .unwrap_or(0)
            };
            let runs = runs_of(&plan.anchor, &plan.anchored)
                + plan
                    .others
                    .iter()
                    .map(|g| runs_of(&g.anchor, &g.assets))
                    .sum::<usize>();
            return Ok(Outcome::Backfill { partitions, runs });
        }
        let positions = self.positions();
        if positions.is_empty() {
            return Err("no partitions chosen".to_owned());
        }
        let single = positions.len() == 1
            && !self.force_backfill
            && plan.derived.is_empty()
            && one_job(app, &self.assets);
        if single {
            return Ok(Outcome::Run(
                plan.anchor.partitions[positions[0]].key.clone(),
            ));
        }
        let runs: usize = plan
            .spaces
            .iter()
            .filter(|s| plan.anchored.contains(&s.asset.to_slash()))
            .map(|s| s.runs(positions.len()))
            .max()
            .unwrap_or(0);
        Ok(Outcome::Backfill {
            partitions: positions.len(),
            runs,
        })
    }

    /// The write the dialog launches.
    ///
    /// # Errors
    ///
    /// Why it cannot launch yet (nothing chosen, bad tags, unreadable
    /// config file).
    pub fn action(&self, app: &App) -> Result<AppAction, String> {
        let outcome = self.outcome(app)?;
        let plan = self.plan().ok_or("loading the partitions…")?;
        let tags = parse_tags(self.tags.value())?;
        let config = read_config(self.config.value())?;
        let title = Some(self.title.value().trim().to_owned()).filter(|t| !t.is_empty());
        if let Outcome::Run(partition) = outcome {
            return Ok(AppAction::Materialize {
                assets: self.assets.clone(),
                partition: Some(partition),
                tags,
                config,
            });
        }
        if !plan.others.is_empty() {
            // One backfill per scheme; the main one takes everything not in
            // another scheme's group (its derived and unpartitioned assets).
            let elsewhere: BTreeSet<&String> =
                plan.others.iter().flat_map(|g| g.assets.iter()).collect();
            let main: Vec<String> = self
                .assets
                .iter()
                .filter(|a| !elsewhere.contains(a))
                .cloned()
                .collect();
            let backfill = |anchor: &PartitionSpace, assets: Vec<String>| {
                let positions = self.pick.positions(anchor);
                let partitions = match Wire::of(anchor, &positions, self.pick.is_everything()) {
                    Wire::All => Vec::new(),
                    wire => wire.keys(anchor),
                };
                AppAction::Backfill {
                    assets,
                    partitions,
                    ranges: Vec::new(),
                    tags: tags.clone(),
                    title: title.clone(),
                    config: config.clone(),
                }
            };
            let mut actions = vec![backfill(&plan.anchor, main)];
            for group in &plan.others {
                if !self.pick.positions(&group.anchor).is_empty() {
                    actions.push(backfill(&group.anchor, group.assets.clone()));
                }
            }
            return Ok(AppAction::Batch {
                title: format!(
                    "Backfill {} in {} partition schemes",
                    bdag_client::models::format::plural(self.assets.len(), "asset", "assets"),
                    plan.others.len() + 1
                ),
                actions,
            });
        }
        let positions = self.positions();
        let wire = Wire::of(&plan.anchor, &positions, self.pick.is_everything());
        let (partitions, ranges) = match wire {
            Wire::All => (Vec::new(), Vec::new()),
            // Ranges go per asset, so only when every partitioned asset
            // shares the anchor's scheme; otherwise Dagster derives the
            // rest from the anchor's keys.
            Wire::Ranges(ranges) if plan.derived.is_empty() => (
                Vec::new(),
                ranges
                    .into_iter()
                    .map(|(start, end)| KeyRange { start, end })
                    .collect(),
            ),
            wire => (wire.keys(&plan.anchor), Vec::new()),
        };
        Ok(AppAction::Backfill {
            assets: self.assets.clone(),
            partitions,
            ranges,
            tags,
            title,
            config,
        })
    }
}

/// How a launch will go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// One run of this partition.
    Run(String),
    /// An asset backfill.
    Backfill {
        /// Partitions chosen (of the anchor).
        partitions: usize,
        /// Runs it takes (the most of any anchored asset).
        runs: usize,
    },
}

/// Whether `assets` share a code location and an asset job (one run can
/// materialize them).
fn one_job(app: &App, assets: &[String]) -> bool {
    let Some(graph) = app.graph() else {
        return false;
    };
    let nodes: Option<Vec<_>> = assets
        .iter()
        .map(|k| graph.get(&AssetKey::parse(k)).cloned())
        .collect();
    nodes.is_some_and(|n| bdag_client::asset_job(&n).is_ok())
}

/// `key=value, key=value` as tags.
///
/// # Errors
///
/// The part without `=`.
pub fn parse_tags(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut tags = BTreeMap::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (k, v) = part
            .split_once('=')
            .ok_or_else(|| format!("tag `{part}`: write key=value"))?;
        let (k, v) = (k.trim(), v.trim());
        if k.is_empty() {
            return Err(format!("tag `{part}` has no key"));
        }
        tags.insert(k.to_owned(), v.to_owned());
    }
    Ok(tags)
}

/// Run config: empty for the default, `@path` for a file, else YAML.
fn read_config(text: &str) -> Result<Option<String>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let Some(path) = text.strip_prefix('@') else {
        return Ok(Some(text.to_owned()));
    };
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
    std::fs::read_to_string(&expanded)
        .map(Some)
        .map_err(|e| format!("{path}: {e}"))
}

/// The plan for `assets` from their loaded spaces.
///
/// # Errors
///
/// When the most upstream partitioned assets use different schemes (one
/// choice cannot cover them), naming two of them.
pub fn plan(
    graph: &AssetGraph,
    assets: &[String],
    spaces: Vec<PartitionSpace>,
) -> Result<Plan, String> {
    let partitioned: BTreeSet<String> = spaces.iter().map(|s| s.asset.to_slash()).collect();
    let unpartitioned: Vec<String> = assets
        .iter()
        .filter(|a| !partitioned.contains(*a))
        .cloned()
        .collect();
    // The anchors: partitioned assets with no partitioned ancestor in the
    // selection.
    let roots: Vec<&PartitionSpace> = spaces
        .iter()
        .filter(|s| {
            !graph
                .walk(&s.asset, Direction::Upstream, None)
                .iter()
                .any(|(_, k)| partitioned.contains(&k.to_slash()))
        })
        .collect();
    let first = roots
        .first()
        .copied()
        .ok_or("none of these assets is partitioned")?;
    // The schemes of the most upstream assets, in order: the first is the
    // main one (chosen in the lists), the rest get their own backfills.
    let mut schemes: Vec<String> = Vec::new();
    for root in &roots {
        let scheme = root.scheme();
        if !schemes.contains(&scheme) {
            schemes.push(scheme);
        }
    }
    let group_of_scheme = |scheme: &str| schemes.iter().position(|s| s == scheme);
    // A derived asset goes with the first root upstream of it.
    let group_of_derived = |space: &PartitionSpace| {
        let upstream: BTreeSet<String> = graph
            .walk(&space.asset, Direction::Upstream, None)
            .into_iter()
            .map(|(_, k)| k.to_slash())
            .collect();
        roots
            .iter()
            .find(|r| upstream.contains(&r.asset.to_slash()))
            .and_then(|r| group_of_scheme(&r.scheme()))
            .unwrap_or(0)
    };
    let mut groups: Vec<(Vec<String>, Vec<String>)> = vec![(Vec::new(), Vec::new()); schemes.len()];
    for space in &spaces {
        let name = space.asset.to_slash();
        match group_of_scheme(&space.scheme()) {
            Some(g) => groups[g].0.push(name),
            None => groups[group_of_derived(space)].1.push(name),
        }
    }
    let anchor_of = |scheme: &str| {
        let base = roots
            .iter()
            .find(|r| r.scheme() == scheme)
            .copied()
            .unwrap_or(first);
        base.merged(spaces.iter().filter(|s| s.scheme() == scheme))
    };
    let mut groups = groups.into_iter();
    let (anchored, derived) = groups.next().unwrap_or_default();
    let others = schemes
        .iter()
        .skip(1)
        .zip(groups)
        .map(|(scheme, (own, derived))| SchemeGroup {
            anchor: anchor_of(scheme),
            assets: own.into_iter().chain(derived).collect(),
        })
        .collect();
    Ok(Plan {
        anchor: anchor_of(&schemes[0]),
        anchored,
        derived,
        unpartitioned,
        spaces,
        others,
    })
}

/// The refusal when a launch can't join the dialog that is open.
pub(crate) const BUSY: &str = "another dialog is open; to launch several things for one \
    approval, use bdag.launch_runs (each partitioned launch naming its partitions)";

impl App {
    /// Open the launch dialog for `assets`, starting from `preset` (and on
    /// `selected` keys, when given).
    pub(crate) fn open_launch(
        &mut self,
        assets: Vec<String>,
        preset: Preset,
        selected: Vec<String>,
    ) -> Update<Msg> {
        if assets.is_empty() {
            return Update::none();
        }
        self.launch_requests += 1;
        let keys: Vec<AssetKey> = assets.iter().map(|k| AssetKey::parse(k)).collect();
        let mut launch = Launch::new(assets, self.launch_requests);
        launch.pick.preset = preset;
        launch.preset_cursor = Preset::ALL.iter().position(|p| *p == preset).unwrap_or(0);
        launch.select_after_load = selected;
        self.modal = Some(Modal::Launch(Box::new(launch)));
        // Without a connection (offline, tests) the data never comes.
        let Some(client) = self.client.clone() else {
            return Update::redraw();
        };
        Update::redraw().with_command(crate::tasks::partition_spaces(
            &client,
            self.launch_requests,
            keys,
        ))
    }

    /// The selection's partition data arrived.
    pub(crate) fn partition_spaces_loaded(
        &mut self,
        request: u64,
        result: Result<Vec<PartitionSpace>, String>,
    ) -> Update<Msg> {
        let graph = self.graph().cloned();
        let launch = match self.modal.as_mut() {
            Some(Modal::Launch(l)) if l.request == request => l,
            _ => match self.launch_stash.as_mut() {
                Some(l) if l.request == request => l,
                _ => return Update::none(),
            },
        };
        launch.plan = Some(result.and_then(|spaces| {
            let graph = graph.ok_or("the asset graph is still loading")?;
            plan(&graph, &launch.assets, spaces)
        }));
        let mut selected = std::mem::take(&mut launch.select_after_load);
        let keys = launch.keys(0);
        for (start, end) in std::mem::take(&mut launch.ranges_after_load) {
            let position = |k: &str| keys.iter().position(|x| x == k);
            if let (Some(a), Some(b)) = (position(&start), position(&end)) {
                selected.extend(keys[a.min(b)..=a.max(b)].iter().cloned());
            }
        }
        launch.select_keys(&selected);
        // A custom choice with nothing in it starts on the latest partition.
        if launch.pick.preset == Preset::Custom
            && launch.pick.primary.is_empty()
            && let Some(last) = launch.keys(0).len().checked_sub(1)
        {
            launch.pick.primary.insert(last);
            launch.lists[0].selected = last;
            if launch.focus == Section::Presets {
                launch.focus = Section::List(0);
            }
        }
        Update::redraw()
    }

    /// Launch: preview the write and confirm it, keeping the dialog to
    /// come back to if the confirmation is declined.
    pub(crate) fn launch_submit(&mut self) -> Update<Msg> {
        let Some(Modal::Launch(launch)) = self.modal.as_ref() else {
            return Update::none();
        };
        match launch.action(self) {
            Ok(action) => {
                let Some(Modal::Launch(mut launch)) = self.modal.take() else {
                    return Update::none();
                };
                let reply = launch.reply.take();
                self.launch_stash = Some(launch);
                let update = self.request_action(action, reply);
                // Refused: back to the dialog (the reason is a toast).
                if self.modal.is_none()
                    && let Some(launch) = self.launch_stash.take()
                {
                    self.modal = Some(Modal::Launch(launch));
                }
                update
            }
            Err(reason) => {
                self.toast(Tone::Warning, reason);
                Update::redraw()
            }
        }
    }

    /// Close the dialog (telling a waiting assistant).
    pub(crate) fn close_launch(&mut self) -> Update<Msg> {
        if let Some(Modal::Launch(mut launch)) = self.modal.take()
            && let Some(reply) = launch.reply.take()
        {
            let _ = reply.send(Err("the user closed the launch dialog".to_owned()));
        }
        Update::redraw()
    }

    /// The assistant proposes a launch: unpartitioned assets go to the
    /// confirmation; partitioned ones open the dialog pre-filled.
    pub(crate) fn launch_for_assistant(
        &mut self,
        request: bdag_assistant_models::LaunchRequest,
        reply: crate::msg::Reply,
    ) -> Update<Msg> {
        let checked = (|| {
            let graph = self.graph().ok_or("the asset graph is still loading")?;
            if request.assets.is_empty() {
                return Err("no assets given".to_owned());
            }
            let mut partitioned = false;
            for key in &request.assets {
                let node = graph
                    .get(&AssetKey::parse(key))
                    .ok_or_else(|| format!("unknown asset `{key}`"))?;
                partitioned |= node.is_partitioned;
            }
            Ok(partitioned)
        })();
        let partitioned = match checked {
            Ok(p) => p,
            Err(e) => {
                let _ = reply.send(Err(e));
                return Update::none();
            }
        };
        self.assistant.open = true;
        // Straight to the confirmation (where launches requested together
        // join one): unpartitioned assets, or one named partition while
        // another launch is waiting there.
        let one_partition = (request.partitions.len() == 1
            && request.ranges.is_empty()
            && request.preset.is_none()
            && !request.force_backfill)
            .then(|| request.partitions[0].clone());
        let joining = matches!(&self.modal, Some(Modal::Confirm(c)) if !c.replies.is_empty());
        if !partitioned || (joining && one_partition.is_some()) {
            return self.request_action(
                AppAction::Materialize {
                    assets: request.assets,
                    partition: if partitioned { one_partition } else { None },
                    tags: request.tags,
                    config: request.config,
                },
                Some(reply),
            );
        }
        if self.modal.is_some() {
            let _ = reply.send(Err(BUSY.to_owned()));
            return Update::none();
        }
        let preset = match request.preset.as_deref() {
            Some("all") => Preset::All,
            Some("failed") => Preset::Failed,
            Some("missing") => Preset::Missing,
            Some("failed_or_missing") => Preset::FailedOrMissing,
            _ => Preset::Custom,
        };
        let update = self.open_launch(request.assets, preset, request.partitions);
        if let Some(Modal::Launch(launch)) = self.modal.as_mut() {
            launch.ranges_after_load = request
                .ranges
                .into_iter()
                .map(|r| (r.start, r.end))
                .collect();
            let tags: Vec<String> = request
                .tags
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            launch.tags.set(&tags.join(", "));
            if let Some(config) = &request.config {
                launch.config.set(config);
            }
            if let Some(title) = &request.title {
                launch.title.set(title);
            }
            launch.force_backfill = request.force_backfill;
            launch.reply = Some(reply);
        }
        update
    }

    /// The confirmation was declined: back to the dialog as it was.
    pub(crate) fn restore_launch(&mut self) -> bool {
        if self.modal.is_none()
            && let Some(launch) = self.launch_stash.take()
        {
            self.modal = Some(Modal::Launch(launch));
            return true;
        }
        false
    }

    /// Add the typed key to the dynamic partitions set (a confirmed write),
    /// then reload with it selected.
    fn launch_add_key(&mut self) -> Update<Msg> {
        let Some(Modal::Launch(launch)) = self.modal.as_mut() else {
            return Update::none();
        };
        let key = launch.choice.value().trim().to_owned();
        let Some(set) = launch.dynamic_set(launch.choice_dim) else {
            return Update::none();
        };
        let Some(asset) = launch.plan().map(|p| p.anchor.asset.to_slash()) else {
            return Update::none();
        };
        if key.is_empty() {
            launch.error = Some("type the new partition's key".to_owned());
            return Update::redraw();
        }
        if launch.keys(launch.choice_dim).contains(&key) {
            launch.error = Some(format!("`{key}` already exists"));
            return Update::redraw();
        }
        launch.adding = false;
        launch.choice.clear();
        launch.select_after_load = vec![key.clone()];
        let Some(Modal::Launch(launch)) = self.modal.take() else {
            return Update::none();
        };
        self.launch_stash = Some(launch);
        let update = self.request_action(AppAction::AddDynamicPartition { asset, set, key }, None);
        if self.modal.is_none() {
            self.restore_launch();
        }
        update
    }

    /// After a dynamic key was added: reload the dialog's data.
    pub(crate) fn reload_launch(&mut self) -> Update<Msg> {
        let Some(client) = self.client.clone() else {
            return Update::none();
        };
        self.restore_launch();
        let Some(Modal::Launch(launch)) = self.modal.as_mut() else {
            return Update::none();
        };
        self.launch_requests += 1;
        launch.request = self.launch_requests;
        launch.plan = None;
        let keys: Vec<AssetKey> = launch.assets.iter().map(|k| AssetKey::parse(k)).collect();
        Update::redraw().with_command(crate::tasks::partition_spaces(
            &client,
            self.launch_requests,
            keys,
        ))
    }

    /// A key in the dialog.
    #[allow(clippy::too_many_lines)] // one arm per key
    pub(crate) fn launch_action(&mut self, action: Action) -> Update<Msg> {
        let Some(Modal::Launch(launch)) = self.modal.as_mut() else {
            return Update::none();
        };
        let sections = launch.sections();
        let at = sections
            .iter()
            .position(|s| *s == launch.focus)
            .unwrap_or(0);
        let step = |delta: isize| {
            let n = isize::try_from(sections.len()).unwrap_or(1);
            let i = (isize::try_from(at).unwrap_or(0) + delta).rem_euclid(n);
            sections[usize::try_from(i).unwrap_or(0)]
        };
        match action {
            Action::LaunchNext => launch.focus = step(1),
            Action::LaunchPrevious => launch.focus = step(-1),
            Action::LaunchClose => return self.close_launch(),
            Action::LaunchGo => return self.launch_submit(),
            Action::LaunchPreview => launch.preview = !launch.preview,
            Action::LaunchRetry => {
                if matches!(launch.plan, Some(Err(_))) {
                    return self.reload_launch();
                }
            }
            Action::LaunchAll => launch.use_preset(Preset::All),
            Action::LaunchFailed => launch.use_preset(Preset::Failed),
            Action::LaunchMissing => launch.use_preset(Preset::Missing),
            Action::LaunchFailedOrMissing => launch.use_preset(Preset::FailedOrMissing),
            Action::LaunchType => {
                if let Section::List(dim) = launch.focus {
                    launch.choice_dim = dim;
                }
                launch.adding = false;
                launch.focus = Section::Choice;
            }
            Action::LaunchAddKey => {
                let dim = match launch.focus {
                    Section::List(d) => d,
                    _ => 0,
                };
                if launch.dynamic_set(dim).is_some() {
                    launch.choice_dim = dim;
                    launch.adding = true;
                    launch.choice.clear();
                    launch.focus = Section::Choice;
                } else {
                    self.toast(Tone::Info, "Only dynamic partitions take new keys");
                }
            }
            Action::LaunchLeft | Action::LaunchRight | Action::LaunchUp | Action::LaunchDown => {
                let delta: isize = match action {
                    Action::LaunchLeft | Action::LaunchUp => -1,
                    _ => 1,
                };
                match launch.focus {
                    Section::Presets => {
                        let n = Preset::ALL.len();
                        if matches!(action, Action::LaunchLeft | Action::LaunchRight) {
                            launch.preset_cursor = usize::try_from(
                                (isize::try_from(launch.preset_cursor).unwrap_or(0) + delta)
                                    .rem_euclid(isize::try_from(n).unwrap_or(1)),
                            )
                            .unwrap_or(0);
                        } else {
                            launch.focus = step(delta);
                        }
                    }
                    Section::List(dim) => {
                        let len = launch.keys(dim).len();
                        // Left and right move between the two lists.
                        if matches!(action, Action::LaunchLeft | Action::LaunchRight)
                            && sections.contains(&Section::List(1))
                        {
                            launch.focus = Section::List(usize::from(delta > 0));
                        } else if len > 0 {
                            launch.lists[dim].move_by(delta, len, 10);
                        }
                    }
                    _ => launch.focus = step(delta),
                }
            }
            Action::LaunchExtendUp | Action::LaunchExtendDown => {
                if launch.focus == Section::List(0) {
                    let len = launch.keys(0).len();
                    let from = launch.mark.unwrap_or(launch.lists[0].selected);
                    let delta = if action == Action::LaunchExtendUp {
                        -1
                    } else {
                        1
                    };
                    launch.lists[0].move_by(delta, len, 10);
                    let to = launch.lists[0].selected;
                    launch.mark = Some(from);
                    launch.choose_range(from, to);
                }
            }
            Action::LaunchToggle => match launch.focus {
                Section::Presets => {
                    let preset = Preset::ALL[launch.preset_cursor];
                    launch.use_preset(preset);
                }
                Section::List(dim) => {
                    let index = launch.lists[dim].selected;
                    if index < launch.keys(dim).len() {
                        launch.toggle(dim, index);
                    }
                }
                Section::OnlyFailedOrMissing => {
                    launch.pick.only_failed_or_missing = !launch.pick.only_failed_or_missing;
                }
                Section::ForceBackfill => launch.force_backfill = !launch.force_backfill,
                Section::Buttons => return self.launch_submit(),
                _ => {}
            },
            _ => return Update::none(),
        }
        Update::redraw()
    }

    /// Enter in one of the dialog's text boxes.
    pub(crate) fn launch_submit_field(&mut self) -> Update<Msg> {
        let Some(Modal::Launch(launch)) = self.modal.as_mut() else {
            return Update::none();
        };
        match launch.focus {
            Section::Choice if launch.adding => self.launch_add_key(),
            Section::Choice => {
                match launch.apply_choice() {
                    Ok(()) => {
                        launch.error = None;
                        launch.focus = Section::List(launch.choice_dim);
                    }
                    Err(e) => launch.error = Some(e),
                }
                Update::redraw()
            }
            _ => self.launch_submit(),
        }
    }

    /// Escape in one of the dialog's text boxes: leave it.
    pub(crate) fn launch_cancel_field(&mut self) -> Update<Msg> {
        let Some(Modal::Launch(launch)) = self.modal.as_mut() else {
            return Update::none();
        };
        launch.adding = false;
        launch.error = None;
        launch.focus = if launch.focus == Section::Choice && launch.plan().is_some() {
            Section::List(launch.choice_dim)
        } else {
            Section::Presets
        };
        Update::redraw()
    }

    /// A click in the dialog.
    pub(crate) fn launch_click(&mut self, hit: Hit, double: bool) -> Update<Msg> {
        let Some(Modal::Launch(launch)) = self.modal.as_mut() else {
            return Update::none();
        };
        match hit {
            Hit::Preset(preset) => {
                launch.focus = Section::Presets;
                launch.use_preset(preset);
            }
            Hit::Strip(first, count) => {
                launch.focus = Section::List(0);
                launch.lists[0].selected = first;
                launch.customize();
                // A cell covers `count` partitions: toggle them together.
                let all = (first..first + count).all(|i| launch.pick.primary.contains(&i));
                for i in first..first + count {
                    if all {
                        launch.pick.primary.remove(&i);
                    } else {
                        launch.pick.primary.insert(i);
                    }
                }
            }
            Hit::Row(dim, index) => {
                launch.focus = Section::List(dim);
                launch.lists[dim].selected = index;
                launch.toggle(dim, index);
            }
            Hit::Section(section) => {
                launch.focus = section;
                match section {
                    Section::OnlyFailedOrMissing => {
                        launch.pick.only_failed_or_missing = !launch.pick.only_failed_or_missing;
                    }
                    Section::ForceBackfill => launch.force_backfill = !launch.force_backfill,
                    _ => {}
                }
            }
            Hit::AddKey => {
                launch.choice_dim = 0;
                launch.adding = true;
                launch.choice.clear();
                launch.focus = Section::Choice;
            }
            Hit::Retry => return self.reload_launch(),
            Hit::Button(Button::Preview) => launch.preview = !launch.preview,
            Hit::Button(Button::Cancel) => return self.close_launch(),
            Hit::Button(Button::Launch) => return self.launch_submit(),
        }
        let _ = double;
        Update::redraw()
    }

    /// A shift+drag or shift+click on the strip or the first list: choose
    /// the range from the last toggled key.
    pub(crate) fn launch_extend_to(&mut self, index: usize) -> Update<Msg> {
        let Some(Modal::Launch(launch)) = self.modal.as_mut() else {
            return Update::none();
        };
        let from = launch.mark.unwrap_or(index);
        launch.choose_range(from, index);
        launch.lists[0].selected = index;
        Update::redraw()
    }
}

/// A short status word.
#[must_use]
pub const fn state_word(state: PartitionState) -> &'static str {
    match state {
        PartitionState::Materialized => "materialized",
        PartitionState::Failed => "failed",
        PartitionState::Missing => "missing",
        PartitionState::Materializing => "running",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_parse_and_refuse_nonsense() {
        let tags = parse_tags("team=data, priority = high").unwrap();
        assert_eq!(tags["team"], "data");
        assert_eq!(tags["priority"], "high");
        assert!(parse_tags("oops").is_err());
        assert!(parse_tags("=x").is_err());
        assert!(parse_tags("").unwrap().is_empty());
    }
}
