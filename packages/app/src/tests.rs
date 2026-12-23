//! Headless rendering and interaction tests (no network).

use bdag_assistant_models::{AppAction, Screen, Target};
use bdag_client::models::{
    AssetKey, AssetNode, InstigationStatus, InstigationType, Instigator, LogsPage, PartitionState,
    PartitionStatus, RepoAddress, RunEvent, RunStatus, RunSummary,
};
use bdag_config::{Config, default_envs};
use bmux_keyboard::{KeyCode, KeyStroke, Modifiers};
use bmux_tui::event::Event;
use serde_json::json;

use crate::msg::Msg;
use crate::render_to_text;
use crate::state::{App, AssetTab, Focus, Launch, Modal};

fn key(code: KeyCode) -> Event {
    Event::Key(KeyStroke {
        key: code,
        modifiers: Modifiers::NONE,
    })
}

/// A key as the terminal reports it: Shift+letter is the lowercase letter
/// with Shift (bmux's canonical form).
pub fn ch(c: char) -> Event {
    if c.is_ascii_uppercase() {
        Event::Key(KeyStroke {
            key: KeyCode::Char(c.to_ascii_lowercase()),
            modifiers: Modifiers {
                shift: true,
                ..Modifiers::NONE
            },
        })
    } else {
        key(KeyCode::Char(c))
    }
}

/// A config with example `staging` and protected `prod` envs.
fn test_config() -> Config {
    let mut config = Config::default();
    let env = |url: &str, protected: bool| {
        let mut e = default_envs()["local"].clone();
        e.url = url.to_owned();
        e.web_url = None;
        e.protected = protected;
        e
    };
    config.env.insert(
        "staging".to_owned(),
        env("https://dagster.staging.example.com/graphql", false),
    );
    config.env.insert(
        "prod".to_owned(),
        env("https://dagster.example.com/graphql", true),
    );
    config
}

pub fn launch(env: &str) -> Launch {
    let config = test_config();
    Launch {
        env: config.env[env].clone(),
        env_name: env.to_owned(),
        config,
        open: None,
        filter: None,
        bcode: None,
        warnings: Vec::new(),
        appearance: None,
        panes: None,
        config_source: None,
    }
}

/// The loaded user config and an env from it, for the live preview.
fn live_launch(env: Option<&str>) -> Launch {
    let loaded = bdag_config::load().expect("config");
    let (env_name, env) = loaded.env(env).expect("env");
    Launch {
        env,
        env_name,
        config: loaded.config,
        open: None,
        filter: None,
        bcode: None,
        warnings: Vec::new(),
        appearance: None,
        panes: None,
        config_source: None,
    }
}

pub fn node(key: &str, group: &str, location: &str, deps: &[&str], partitioned: bool) -> AssetNode {
    serde_json::from_value(json!({
        "id": key,
        "assetKey": {"path": key.split('/').collect::<Vec<_>>()},
        "groupName": group,
        "jobNames": ["__ASSET_JOB"],
        "isPartitioned": partitioned,
        "isMaterializable": true,
        "dependencyKeys": deps.iter().map(|d| json!({"path": d.split('/').collect::<Vec<_>>()})).collect::<Vec<_>>(),
        "repository": {"name": "__repository__", "location": {"name": location}},
    }))
    .unwrap()
}

/// Fill `dependedByKeys` like the server does.
pub fn with_reverse_edges(mut nodes: Vec<AssetNode>) -> Vec<AssetNode> {
    let edges: Vec<(AssetKey, AssetKey)> = nodes
        .iter()
        .flat_map(|n| {
            n.dependency_keys
                .iter()
                .map(|d| (d.clone(), n.asset_key.clone()))
                .collect::<Vec<_>>()
        })
        .collect();
    for (up, down) in edges {
        if let Some(n) = nodes.iter_mut().find(|n| n.asset_key == up) {
            n.depended_by_keys.push(down);
        }
    }
    nodes
}

fn run(id: &str, status: RunStatus, target: &str) -> RunSummary {
    serde_json::from_value(json!({
        "runId": id, "status": status, "jobName": "__ASSET_JOB", "creationTime": 1.0e9,
        "startTime": 1.0e9, "endTime": 1.0e9 + 30.0,
        "tags": [{"key": "dagster/partition", "value": "eu"}],
        "assetSelection": [{"path": target.split('/').collect::<Vec<_>>()}],
        "canTerminate": false
    }))
    .unwrap()
}

/// An app with sample data loaded (no network).
pub fn app_with_data(env: &str) -> App {
    let mut app = App::new(launch(env));
    app.client = None;
    let _ = app.on_message(Msg::Graph(Ok(with_reverse_edges(vec![
        node(
            "bronze/eu/orders/orders_raw",
            "sales",
            "ingest_eu",
            &[],
            true,
        ),
        node(
            "silver/eu/orders/orders_daily",
            "sales",
            "ingest_eu",
            &["bronze/eu/orders/orders_raw"],
            true,
        ),
        node(
            "gold/sales/revenue",
            "sales",
            "analytics",
            &["silver/eu/orders/orders_daily"],
            false,
        ),
        node(
            "silver/eu/billing/invoices",
            "billing",
            "ingest_eu",
            &[],
            false,
        ),
    ]))));
    let _ = app.on_message(Msg::Runs(Ok(vec![
        run(
            "aaaaaaaa-1111",
            RunStatus::Failure,
            "silver/eu/orders/orders_daily",
        ),
        run("bbbbbbbb-2222", RunStatus::Started, "gold/sales/revenue"),
    ])));
    let _ = app.on_message(Msg::Instigators(Ok(vec![Instigator {
        name: "orders_weekly".to_owned(),
        kind: InstigationType::Schedule,
        status: InstigationStatus::Stopped,
        address: RepoAddress {
            location: "analytics".to_owned(),
            repository: "__repository__".to_owned(),
        },
        state_id: "s".to_owned(),
        selector_id: "sel".to_owned(),
        cron: Some("0 6 * * 1".to_owned()),
        timezone: Some("UTC".to_owned()),
        sensor_type: None,
        min_interval_secs: None,
        description: None,
        next_tick: None,
        upcoming: Vec::new(),
        cursor: None,
        ticks: Vec::new(),
        targets: vec!["orders_job".to_owned()],
    }])));
    app
}

pub fn screen(app: &mut App, w: u16, h: u16) -> String {
    render_to_text(app, w, h).join("\n")
}

#[test]
fn assets_tab_lists_and_docks_detail() {
    let mut app = app_with_data("staging");
    let text = screen(&mut app, 160, 40);
    assert!(text.contains("bdag"), "{text}");
    assert!(text.contains("STAGING"), "{text}");
    assert!(text.contains("silver/eu/orders/orders_daily"), "{text}");
    assert!(text.contains("Overview"), "{text}");
    assert!(text.contains("ingest_eu"), "{text}");
}

#[test]
fn prod_badge_and_typed_confirmation() {
    let mut app = app_with_data("prod");
    assert!(screen(&mut app, 140, 30).contains("PROD"));
    // gold/sales/revenue is unpartitioned: m opens a protected confirm.
    let _ = app.go(Target::Asset {
        key: "gold/sales/revenue".to_owned(),
    });
    let _ = app.on_event(&ch('m'));
    match &app.modal {
        Some(Modal::Confirm(c)) => {
            assert!(c.typed.is_some(), "prod needs the env name typed");
            assert!(c.lines.iter().any(|l| l.contains("PROTECTED")));
        }
        other => panic!("expected confirm, got {other:?}"),
    }
    let text = screen(&mut app, 140, 30);
    assert!(text.contains("type prod to confirm"), "{text}");
    // Wrong name: still open.
    for c in "staging".chars() {
        let _ = app.on_event(&ch(c));
    }
    let _ = app.on_event(&key(KeyCode::Enter));
    assert!(matches!(app.modal, Some(Modal::Confirm(_))));
    let _ = app.on_event(&key(KeyCode::Escape));
    assert!(app.modal.is_none());
}

#[test]
fn filter_uses_selection_syntax() {
    let mut app = app_with_data("staging");
    let _ = app.on_event(&ch('/'));
    for c in "group:billing".chars() {
        let _ = app.on_event(&ch(c));
    }
    assert_eq!(app.assets.visible.len(), 1);
    let _ = app.on_event(&key(KeyCode::Escape));
    assert_eq!(app.assets.visible.len(), 4);
}

#[test]
fn lineage_tab_shows_neighbors() {
    let mut app = app_with_data("staging");
    let _ = app.go(Target::Asset {
        key: "silver/eu/orders/orders_daily".to_owned(),
    });
    let _ = app.on_event(&ch('L'));
    assert_eq!(app.assets.tab, AssetTab::Lineage);
    let text = screen(&mut app, 160, 40);
    assert!(text.contains("Upstream (1)"), "{text}");
    assert!(text.contains("Downstream (1)"), "{text}");
    assert!(text.contains("bronze/eu/orders/orders_raw"), "{text}");
}

/// A daily partition space for `key` with these states.
pub fn daily_space(
    key: &str,
    states: &[PartitionState],
) -> bdag_client::models::partition_pick::PartitionSpace {
    use bdag_client::models::partition_pick::{Dimension, PartitionKind, PartitionSpace};
    let keys: Vec<String> = (1..=states.len())
        .map(|d| format!("2026-11-{d:02}"))
        .collect();
    PartitionSpace {
        asset: AssetKey::parse(key),
        kind: PartitionKind::TimeWindow,
        description: "Daily, starting 2026-11-01 UTC.".to_owned(),
        dimensions: vec![Dimension {
            name: "default".to_owned(),
            kind: PartitionKind::TimeWindow,
            dynamic_set: None,
            keys: keys.clone(),
        }],
        partitions: keys
            .into_iter()
            .zip(states)
            .map(|(key, state)| PartitionStatus { key, state: *state })
            .collect(),
        policy: None,
    }
}

/// Answer the open launch dialog's load.
fn load_launch(app: &mut App, spaces: Vec<bdag_client::models::partition_pick::PartitionSpace>) {
    let request = app.launch_requests;
    let _ = app.partition_spaces_loaded(request, Ok(spaces));
}

#[test]
fn materializing_a_partitioned_asset_opens_the_launch_dialog() {
    use PartitionState::{Failed as F, Materialized as M, Missing as X};
    let mut app = app_with_data("staging");
    let _ = app.go(Target::Asset {
        key: "silver/eu/orders/orders_daily".to_owned(),
    });
    let _ = app.on_event(&ch('m'));
    assert!(
        matches!(app.modal, Some(Modal::Launch(_))),
        "{:?}",
        app.modal
    );
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("loading partitions"), "{frame}");
    load_launch(
        &mut app,
        vec![daily_space(
            "silver/eu/orders/orders_daily",
            &[M, F, X, M, X],
        )],
    );
    let frame = screen(&mut app, 160, 44);
    assert!(
        frame.contains("Failed 1") && frame.contains("Missing 2"),
        "{frame}"
    );
    // It starts on the latest partition: one run.
    assert!(frame.contains("→ 1 run of 2026-11-05"), "{frame}");
    let _ = app.on_event(&key(KeyCode::Enter));
    match &app.modal {
        Some(Modal::Confirm(c)) => {
            assert!(
                c.lines.iter().any(|l| l == "partition: 2026-11-05"),
                "{:?}",
                c.lines
            );
        }
        other => panic!("expected a confirmation, got {other:?}"),
    }
    // Declining goes back to the dialog as it was.
    let _ = app.on_event(&key(KeyCode::Escape));
    assert!(
        matches!(app.modal, Some(Modal::Launch(_))),
        "{:?}",
        app.modal
    );
    // Failed and missing: a backfill, sent as ranges.
    let _ = app.on_event(&ch('b'));
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("→ backfill · 3 partitions"), "{frame}");
    let _ = app.on_event(&key(KeyCode::Enter));
    match &app.modal {
        Some(Modal::Confirm(c)) => match &c.action {
            AppAction::Backfill { ranges, .. } => {
                let spans: Vec<(&str, &str)> = ranges
                    .iter()
                    .map(|r| (r.start.as_str(), r.end.as_str()))
                    .collect();
                assert_eq!(
                    spans,
                    [("2026-11-02", "2026-11-03"), ("2026-11-05", "2026-11-05")]
                );
            }
            other => panic!("expected a backfill, got {other:?}"),
        },
        other => panic!("expected a confirmation, got {other:?}"),
    }
}

#[test]
fn runs_tab_and_run_page() {
    let mut app = app_with_data("staging");
    let _ = app.on_event(&ch('2'));
    let text = screen(&mut app, 160, 40);
    assert!(text.contains("aaaaaaaa"), "{text}");
    assert!(text.contains("failure"), "{text}");
    let _ = app.on_event(&key(KeyCode::Enter));
    assert!(app.runs.page.is_some());
    assert_eq!(app.focus, Focus::Detail);
    let detail: bdag_client::models::RunDetail = serde_json::from_value(json!({
        "runId": "aaaaaaaa-1111", "status": "FAILURE", "jobName": "__ASSET_JOB",
        "creationTime": 1.0e9, "startTime": 1.0e9, "endTime": 1.0e9 + 30.0, "tags": [],
        "canTerminate": false, "runConfigYaml": "{}",
        "stepStats": [{"stepKey": "orders_daily", "status": "FAILURE",
            "startTime": 1.0e9, "endTime": 1.0e9 + 20.0, "attempts": [{}]}]
    }))
    .unwrap();
    let _ = app.on_message(Msg::RunDetail("aaaaaaaa-1111".to_owned(), Ok(detail)));
    let events: Vec<RunEvent> = serde_json::from_value(json!([
        {"__typename": "RunStartEvent", "message": "Started.", "timestamp": "1000000000000", "level": "DEBUG"},
        {"__typename": "ExecutionStepFailureEvent", "message": "Execution of step failed.",
         "timestamp": "1000000020000", "level": "ERROR", "stepKey": "orders_daily",
         "error": {"message": "KeyError: 'customer_id'", "stack": ["  File x.py, line 3\n"], "errorChain": []}}
    ]))
    .unwrap();
    let _ = app.on_message(Msg::RunLogs(
        "aaaaaaaa-1111".to_owned(),
        Ok(LogsPage {
            events,
            cursor: "c".to_owned(),
            has_more: false,
        }),
    ));
    let text = screen(&mut app, 160, 40);
    assert!(text.contains("orders_daily"), "{text}");
    assert!(text.contains("KeyError"), "{text}");
    // Errors-only and enter opens the stack.
    let _ = app.on_event(&ch('e'));
    let _ = app.on_event(&key(KeyCode::Enter));
    match &app.modal {
        Some(Modal::Text { lines, .. }) => assert!(lines.iter().any(|l| l.contains("x.py"))),
        other => panic!("expected the stack, got {other:?}"),
    }
}

#[test]
fn palette_finds_assets_and_runs() {
    let mut app = app_with_data("staging");
    let _ = app.on_event(&ch(':'));
    for c in "revenue".chars() {
        let _ = app.on_event(&ch(c));
    }
    match &app.modal {
        Some(Modal::Palette { items, .. }) => {
            assert!(
                items.iter().any(|i| i.label == "gold/sales/revenue"),
                "{items:?}"
            );
        }
        other => panic!("expected palette, got {other:?}"),
    }
    let _ = app.on_event(&key(KeyCode::Enter));
    assert_eq!(app.tab, Screen::Assets);
    assert_eq!(
        app.selected_asset(),
        Some(&AssetKey::parse("gold/sales/revenue"))
    );
}

#[test]
fn history_goes_back() {
    let mut app = app_with_data("staging");
    let _ = app.open_target(Target::Asset {
        key: "gold/sales/revenue".to_owned(),
    });
    let _ = app.open_target(Target::Asset {
        key: "silver/eu/billing/invoices".to_owned(),
    });
    let _ = app.on_event(&ch('['));
    assert_eq!(
        app.selected_asset(),
        Some(&AssetKey::parse("gold/sales/revenue"))
    );
}

#[test]
fn read_only_refuses_writes() {
    let mut app = app_with_data("staging");
    app.env.read_only = true;
    let preview = crate::actions::preview(
        &app,
        &AppAction::Terminate {
            run_id: "x".to_owned(),
        },
    );
    assert!(preview.unwrap_err().contains("read-only"));
}

#[test]
fn assistant_host_requests_preview_and_screen() {
    let mut app = app_with_data("staging");
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let _ = app.answer_host(bdag_assistant_models::HostRequest {
        query: bdag_assistant_models::HostQuery::Screen,
        reply: tx,
    });
    let screen = rx.try_recv().unwrap().unwrap();
    assert_eq!(screen["env"], "staging");
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let _ = app.answer_host(bdag_assistant_models::HostRequest {
        query: bdag_assistant_models::HostQuery::Preview(AppAction::materialize(
            vec!["silver/eu/orders/orders_daily".to_owned()],
            None,
        )),
        reply: tx,
    });
    let err = rx.try_recv().unwrap().unwrap_err();
    assert!(err.contains("partitioned"), "{err}");
}

#[test]
fn narrow_terminals_still_render() {
    let mut app = app_with_data("staging");
    for (w, h) in [(60, 14), (80, 24), (100, 30)] {
        let text = screen(&mut app, w, h);
        assert!(text.contains("bdag"), "{w}x{h}\n{text}");
    }
    let mut tiny = app_with_data("staging");
    assert!(screen(&mut tiny, 40, 10).contains("at least"));
}

/// Load real data from an environment and print frames:
/// `BDAG_PREVIEW_ENV=<env from your config> cargo test -p bdag_app live_preview -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs network access to a Dagster env"]
#[allow(clippy::too_many_lines)] // one walk through every screen
async fn live_preview() {
    let env = std::env::var("BDAG_PREVIEW_ENV").ok();
    let mut app = App::new(live_launch(env.as_deref()));
    let client = app.client.clone().expect("client");
    let (graph, runs, instigators, backfills, locations, version) = (
        client.asset_graph().await,
        client
            .runs(&bdag_client::RunsFilter::default(), None, 100)
            .await,
        client.instigators(5).await,
        client.backfills(None, 50).await,
        client.locations().await,
        client.version().await,
    );
    let e = |e: bdag_client::ClientError| e.to_string();
    let _ = app.on_message(Msg::Version(version.map_err(e)));
    let _ = app.on_message(Msg::Locations(locations.map_err(e)));
    let _ = app.on_message(Msg::Graph(graph.map_err(e)));
    let _ = app.on_message(Msg::Runs(runs.map_err(e)));
    let _ = app.on_message(Msg::Instigators(instigators.map_err(e)));
    let _ = app.on_message(Msg::Backfills(backfills.map_err(e)));
    let filter = std::env::var("BDAG_PREVIEW_FILTER").unwrap_or_default();
    let _ = app.go(Target::Screen {
        screen: Screen::Assets,
        filter: Some(filter),
    });
    let _ = render_to_text(&mut app, 170, 45);
    if let Ok(key) = std::env::var("BDAG_PREVIEW_ASSET") {
        let _ = app.go(Target::Asset { key });
    }
    let keys: Vec<AssetKey> = app
        .assets
        .visible
        .iter()
        .take(60)
        .filter_map(|i| app.graph().map(|g| g.nodes()[*i].asset_key.clone()))
        .collect();
    let latest = client.assets_latest(&keys).await;
    let _ = app.on_message(Msg::Latest(keys, latest.map_err(e)));
    if let Some(key) = app.assets.detail_key.clone() {
        let detail = client.asset_detail(&key, 25).await;
        let _ = app.on_message(Msg::AssetDetail(key.clone(), detail.map_err(e)));
    }
    let print = |app: &mut App, title: &str| {
        println!("\n===== {title} =====");
        println!("{}", render_to_text(app, 170, 45).join("\n"));
    };
    print(&mut app, "assets");
    app.assets.tab = AssetTab::Lineage;
    print(&mut app, "lineage");
    // The graph: whole, then around the selection at a few zooms.
    let _ = app.toggle_graph();
    let _ = render_to_text(&mut app, 170, 45);
    let keys = app.graph_status_keys();
    let latest = client.assets_latest(&keys).await;
    let _ = app.on_message(Msg::Latest(keys, latest.map_err(e)));
    if let Some(bounds) = app.assets.graph.layout.as_ref().map(|l| l.bounds) {
        app.assets
            .graph
            .plane
            .frame(bmux_tui_components::plane::WorldBounds::new(
                bounds.min_x,
                bounds.min_y,
                bounds.max_x,
                bounds.max_y,
            ));
        app.assets.graph.plane.settle();
        print(&mut app, "graph: everything");
    }
    for zoom in [0.04, 0.12, 0.3, 1.0, 1.8] {
        let selected = app
            .selected_asset()
            .and_then(|k| app.graph()?.index(k))
            .and_then(|i| app.assets.graph.layout.as_ref()?.position(i));
        if let Some(s) = selected {
            app.assets.graph.focus(s, Some(zoom));
            app.assets.graph.plane.settle();
            let keys = app.graph_status_keys();
            let latest = client.assets_latest(&keys).await;
            let _ = app.on_message(Msg::Latest(keys, latest.map_err(e)));
            print(&mut app, &format!("graph at {zoom}"));
        }
    }
    let _ = app.toggle_graph();
    if let Some(key) = app.assets.detail_key.clone()
        && app
            .graph()
            .and_then(|g| g.get(&key))
            .is_some_and(|n| n.is_partitioned)
    {
        app.assets.tab = AssetTab::Partitions;
        let parts = client.asset_partitions(&key).await;
        let _ = app.on_message(Msg::AssetPartitions(key, parts.map_err(e)));
        print(&mut app, "partitions");
    }
    app.assets.tab = AssetTab::Events;
    print(&mut app, "events");
    app.tab = Screen::Runs;
    let _ = app.on_event(&ch('f'));
    let failed = client
        .runs(&crate::runs_filter::parse_filter("failure"), None, 50)
        .await;
    let _ = app.on_message(Msg::Runs(failed.map_err(e)));
    if let Some(id) = app.runs.preview.as_ref().map(|(id, _)| id.clone()) {
        let detail = client.run_detail(&id).await;
        let _ = app.on_message(Msg::RunDetail(id, detail.map_err(e)));
    }
    print(&mut app, "runs (failures)");
    if let Some(run_id) = app.selected_run().map(|r| r.run_id.clone()) {
        let _ = app.open_run_page(run_id.clone());
        let detail = client.run_detail(&run_id).await;
        let _ = app.on_message(Msg::RunDetail(run_id.clone(), detail.map_err(e)));
        let logs = client.run_logs(&run_id, None, 2000).await;
        let _ = app.on_message(Msg::RunLogs(run_id, logs.map_err(e)));
        print(&mut app, "run page");
    }
    app.runs.page = None;
    app.tab = Screen::Automation;
    print(&mut app, "automation");
    app.tab = Screen::Backfills;
    print(&mut app, "backfills");
    app.tab = Screen::Locations;
    print(&mut app, "locations");
}

/// A medallion-shaped graph: regions × tables through bronze → silver →
/// gold, plus shared dimensions and a few isolated assets.
pub fn app_with_big_graph() -> App {
    let mut app = App::new(launch("staging"));
    app.client = None;
    let _ = app.on_message(Msg::Graph(Ok(big_graph_nodes())));
    app
}

/// The assets of [`app_with_big_graph`].
pub fn big_graph_nodes() -> Vec<AssetNode> {
    let mut nodes = Vec::new();
    let tables = ["orders", "customers", "invoices", "payments", "shipments"];
    for region in ["eu", "us", "apac"] {
        for t in tables {
            nodes.push(node(
                &format!("bronze/{region}/{t}_raw"),
                "ingest",
                region,
                &[],
                true,
            ));
            nodes.push(node(
                &format!("silver/{region}/{t}"),
                "clean",
                region,
                &[&format!("bronze/{region}/{t}_raw"), "dims/calendar"],
                true,
            ));
        }
    }
    nodes.push(node("dims/calendar", "dims", "analytics", &[], false));
    for t in tables {
        let deps: Vec<String> = ["eu", "us", "apac"]
            .iter()
            .map(|r| format!("silver/{r}/{t}"))
            .collect();
        let deps: Vec<&str> = deps.iter().map(String::as_str).collect();
        nodes.push(node(
            &format!("gold/{t}_global"),
            "marts",
            "analytics",
            &deps,
            false,
        ));
    }
    nodes.push(node(
        "gold/revenue",
        "marts",
        "analytics",
        &[
            "gold/orders_global",
            "gold/payments_global",
            "dims/calendar",
        ],
        false,
    ));
    nodes.push(node(
        "reports/board_pack",
        "reports",
        "analytics",
        &[
            "gold/revenue",
            "gold/customers_global",
            "bronze/eu/orders_raw",
        ],
        false,
    ));
    for i in 0..4 {
        nodes.push(node(
            &format!("misc/scratch_{i}"),
            "misc",
            "analytics",
            &[],
            false,
        ));
    }
    with_reverse_edges(nodes)
}

fn graph_frames(zooms: &[f64]) -> Vec<String> {
    let mut app = app_with_big_graph();
    let _ = app.go(Target::Asset {
        key: "gold/revenue".to_owned(),
    });
    let _ = app.on_event(&ch('V'));
    let mut out = Vec::new();
    let _ = render_to_text(&mut app, 160, 44);
    for zoom in zooms {
        let view = &mut app.assets.graph;
        {
            let mut t = view.plane.target();
            t.zoom = *zoom;
            view.plane.set_target(t);
        }
        let sel = app
            .graph()
            .and_then(|g| g.index(&AssetKey::parse("gold/revenue")))
            .and_then(|i| app.assets.graph.layout.as_ref().unwrap().position(i))
            .unwrap();
        app.assets.graph.focus(sel, Some(*zoom));
        app.assets.graph.plane.settle();
        out.push(format!(
            "--- zoom {zoom} ---\n{}",
            screen(&mut app, 160, 44)
        ));
    }
    out
}

#[test]
fn shifted_letters_reach_uppercase_bindings_and_fields() {
    let mut app = app_with_big_graph();
    let _ = app.on_event(&ch('V'));
    assert!(app.graph_active(), "V opens the graph");
    let _ = app.on_event(&ch('V'));
    assert!(!app.graph_active(), "V again returns to the list");
    let _ = app.on_event(&ch('/'));
    for c in "Gold".chars() {
        let _ = app.on_event(&ch(c));
    }
    assert_eq!(app.assets.filter.value(), "Gold");
}

#[test]
fn graph_view_renders_at_every_zoom() {
    let frames = graph_frames(&[0.08, 0.3, 1.0, 2.2]);
    if std::env::var("BDAG_PRINT_FRAMES").is_ok() {
        for f in &frames {
            println!("{f}");
        }
    }
    // Dots and labels when far out; names on pills; full cards up close.
    assert!(frames[0].contains("revenue"), "{}", frames[0]);
    assert!(frames[1].contains("revenue"), "{}", frames[1]);
    assert!(
        frames[2].contains("materialized") || frames[2].contains('…'),
        "{}",
        frames[2]
    );
    assert!(frames[3].contains("upstream"), "{}", frames[3]);
    assert!(frames.iter().all(|f| f.contains("Asset graph")));
}

#[test]
#[ignore = "timing on a large synthetic graph"]
fn graph_scale_timing() {
    let mut app = App::new(launch("staging"));
    app.client = None;
    let n: usize = std::env::var("BDAG_GRAPH_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3000);
    let mut nodes = Vec::new();
    let mut seed: u64 = 7;
    let mut rand = move |m: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        usize::try_from(seed >> 33).unwrap() % m.max(1)
    };
    for i in 0..n {
        let deps: Vec<String> = if i < n / 10 {
            Vec::new()
        } else {
            (0..=rand(3))
                .map(|_| {
                    let up = rand(i);
                    format!("g{}/a{up}", up % 40)
                })
                .collect()
        };
        let deps: Vec<&str> = deps.iter().map(String::as_str).collect();
        nodes.push(node(
            &format!("g{}/a{i}", i % 40),
            &format!("grp{}", i % 40),
            "loc",
            &deps,
            false,
        ));
    }
    let _ = app.on_message(Msg::Graph(Ok(with_reverse_edges(nodes))));
    let t = std::time::Instant::now();
    let _ = app.on_event(&ch('V'));
    println!("layout of {n}: {:?}", t.elapsed());
    let _ = render_to_text(&mut app, 200, 60);
    for zoom in [0.01, 0.1, 0.3, 1.0] {
        {
            let mut t = app.assets.graph.plane.target();
            t.zoom = zoom;
            app.assets.graph.plane.set_target(t);
        }
        app.assets.graph.plane.settle();
        let t = std::time::Instant::now();
        for _ in 0..10 {
            let _ = render_to_text(&mut app, 200, 60);
        }
        println!("frame at {zoom}: {:?}", t.elapsed() / 10);
        if std::env::var("BDAG_PRINT_FRAMES").is_ok() {
            println!("{}", render_to_text(&mut app, 200, 60).join("\n"));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs network access to a Dagster env"]
async fn live_layout_stats() {
    let env = std::env::var("BDAG_PREVIEW_ENV").ok();
    let mut app = App::new(live_launch(env.as_deref()));
    let client = app.client.clone().expect("client");
    let graph = client.asset_graph().await.map_err(|e| e.to_string());
    let _ = app.on_message(Msg::Graph(graph));
    let _ = app.toggle_graph();
    let layout = app.assets.graph.layout.clone().unwrap();
    let mut columns: std::collections::BTreeMap<i64, usize> = std::collections::BTreeMap::new();
    for n in &layout.nodes {
        #[allow(clippy::cast_possible_truncation)]
        let x = n.x as i64;
        *columns.entry(x).or_default() += 1;
    }
    println!("bounds {:?}", layout.bounds);
    println!("columns (x → count): {columns:?}");
    let g = app.graph().unwrap().clone();
    let mut groups: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for n in g.nodes() {
        *groups
            .entry(format!("{}/{}", n.repository.location.name, n.group_name))
            .or_default() += 1;
    }
    println!("groups: {}", groups.len());
    let mut locs: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for (k, v) in &groups {
        *locs
            .entry(k.split('/').next().unwrap().to_owned())
            .or_default() += v;
    }
    println!("locations: {locs:?}");
    let mut by_size: Vec<_> = groups.iter().collect();
    by_size.sort_by_key(|(_, v)| std::cmp::Reverse(**v));
    println!("largest groups: {:?}", &by_size[..12.min(by_size.len())]);
    let isolated = layout
        .nodes
        .iter()
        .enumerate()
        .filter(|(i, _)| layout.incoming[*i].is_empty() && layout.outgoing[*i].is_empty())
        .count();
    println!("isolated: {isolated}");
}

fn click_at(x: u16, y: u16) -> Event {
    Event::Mouse(bmux_tui::event::MouseEvent::new(
        bmux_tui::event::MouseEventKind::Down(bmux_tui::event::MouseButton::Left),
        bmux_tui::geometry::Point::new(x, y),
    ))
}

fn wheel_at(down: bool, x: u16, y: u16) -> Event {
    Event::Mouse(bmux_tui::event::MouseEvent::new(
        if down {
            bmux_tui::event::MouseEventKind::ScrollDown
        } else {
            bmux_tui::event::MouseEventKind::ScrollUp
        },
        bmux_tui::geometry::Point::new(x, y),
    ))
}

/// Draw, then click the middle of `rect`.
fn click(app: &mut App, rect: bmux_tui::geometry::Rect) {
    let _ = app.on_event(&click_at(rect.x + rect.width / 2, rect.y + rect.height / 2));
    let _ = screen(app, 160, 44);
}

/// Wait out the double-click window so the next click is a single one.
fn forget_click(app: &mut App) {
    app.last_click = None;
}

#[test]
fn clicking_tabs_switches_screens() {
    let mut app = app_with_data("staging");
    let _ = screen(&mut app, 160, 44);
    let runs = app
        .regions
        .borrow()
        .tabs
        .iter()
        .find(|(s, _)| *s == Screen::Runs)
        .map(|(_, r)| *r)
        .unwrap();
    click(&mut app, runs);
    assert_eq!(app.tab, Screen::Runs);
}

#[test]
fn clicking_rows_selects_and_double_click_opens() {
    let mut app = app_with_data("staging");
    let _ = screen(&mut app, 160, 44);
    let list = *app
        .regions
        .borrow()
        .lists
        .iter()
        .find(|l| l.kind == crate::state::ListKind::Assets)
        .unwrap();
    let row = |i: u16| bmux_tui::geometry::Rect::new(list.rect.x, list.rect.y + i, 4, 1);
    click(&mut app, row(2));
    assert_eq!(app.assets.rows.selected, 2);
    assert_eq!(app.focus, Focus::List);
    forget_click(&mut app);
    click(&mut app, row(1));
    click(&mut app, row(1));
    assert_eq!(app.assets.rows.selected, 1);
    assert_eq!(app.focus, Focus::Detail, "a double click opens the detail");
}

#[test]
fn clicking_detail_tabs_and_key_hints() {
    let mut app = app_with_data("staging");
    let _ = screen(&mut app, 160, 44);
    let lineage = app
        .regions
        .borrow()
        .asset_tabs
        .iter()
        .find(|(t, _)| *t == AssetTab::Lineage)
        .map(|(_, r)| *r)
        .unwrap();
    click(&mut app, lineage);
    assert_eq!(app.assets.tab, AssetTab::Lineage);
    // Back to the list, then click the "V graph" hint.
    let _ = app.on_event(&key(KeyCode::Escape));
    let _ = screen(&mut app, 160, 44);
    let v = app
        .regions
        .borrow()
        .keys
        .iter()
        .find(|(a, _)| *a == crate::keymap::Action::ToggleGraph)
        .map(|(_, r)| *r)
        .expect("a clickable V hint");
    click(&mut app, v);
    assert!(app.graph_active());
}

#[test]
fn wheel_scrolls_the_list_under_the_pointer() {
    let mut app = app_with_big_graph();
    let _ = screen(&mut app, 160, 44);
    let list = *app
        .regions
        .borrow()
        .lists
        .iter()
        .find(|l| l.kind == crate::state::ListKind::Assets)
        .unwrap();
    let _ = app.on_event(&wheel_at(true, list.rect.x + 2, list.rect.y + 2));
    assert_eq!(app.assets.rows.selected, 3);
}

#[test]
fn palette_runs_commands_by_name() {
    let mut app = app_with_data("staging");
    let _ = screen(&mut app, 160, 44);
    let _ = app.on_event(&ch(':'));
    let Some(Modal::Palette { items, .. }) = &app.modal else {
        panic!("palette");
    };
    // With no query: commands for this screen first.
    assert!(matches!(
        items[0].target,
        crate::state::PaletteTarget::Command(c) if c.scope() == crate::keymap::Scope::Assets
    ));
    for c in "lineage graph".chars() {
        let _ = app.on_event(&ch(c));
    }
    let text = screen(&mut app, 160, 44);
    assert!(
        text.contains("Switch between the list and the lineage graph"),
        "{text}"
    );
    let _ = app.on_event(&key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert!(app.graph_active());

    // A label match beats a keyword match, even from another scope.
    let _ = app.on_event(&ch(':'));
    for c in "fil".chars() {
        let _ = app.on_event(&ch(c));
    }
    let Some(Modal::Palette { items, .. }) = &app.modal else {
        panic!("palette");
    };
    assert_eq!(items[0].label, "Filter the list (search the log on a run)");
    let _ = app.on_event(&key(KeyCode::Escape));

    // A global command, from another context.
    let _ = app.on_event(&ch(':'));
    for c in "show every key".chars() {
        let _ = app.on_event(&ch(c));
    }
    let _ = app.on_event(&key(KeyCode::Enter));
    assert!(matches!(app.modal, Some(Modal::Help { .. })));
    let _ = app.on_event(&key(KeyCode::Escape));

    // Navigation still works, and unavailable commands are not offered.
    let _ = app.on_event(&ch(':'));
    for c in "revenue".chars() {
        let _ = app.on_event(&ch(c));
    }
    let Some(Modal::Palette { items, .. }) = &app.modal else {
        panic!("palette");
    };
    assert!(
        items
            .iter()
            .any(|i| matches!(&i.target, crate::state::PaletteTarget::Open(Target::Asset { key }) if key == "gold/sales/revenue"))
    );
    assert!(!items.iter().any(|i| matches!(
        i.target,
        crate::state::PaletteTarget::Command(crate::keymap::Action::Terminate)
    )));
}

#[test]
fn clicking_palette_rows_and_outside_modals() {
    let mut app = app_with_data("staging");
    let _ = screen(&mut app, 160, 44);
    let _ = app.on_event(&ch(':'));
    for c in "go to runs".chars() {
        let _ = app.on_event(&ch(c));
    }
    let _ = screen(&mut app, 160, 44);
    let list = *app
        .regions
        .borrow()
        .lists
        .iter()
        .find(|l| l.kind == crate::state::ListKind::Palette)
        .unwrap();
    let first = bmux_tui::geometry::Rect::new(list.rect.x, list.rect.y, 4, 1);
    click(&mut app, first);
    click(&mut app, first);
    assert!(app.modal.is_none(), "a double click runs the entry");
    assert_eq!(app.tab, Screen::Runs);

    let _ = app.on_event(&ch('?'));
    let _ = screen(&mut app, 160, 44);
    forget_click(&mut app);
    let _ = app.on_event(&click_at(0, 43));
    assert!(app.modal.is_none(), "a click outside closes the modal");
}

#[test]
fn help_lists_every_command() {
    let mut app = app_with_data("staging");
    let _ = app.on_event(&ch('?'));
    let lines = crate::view::modals::help_lines(&app.keymap);
    for action in crate::keymap::Action::ALL {
        assert!(lines.iter().any(|l| matches!(
            l,
            crate::view::modals::HelpLine::Row(_, what) if *what == action.label()
        )));
    }
    let text = screen(&mut app, 160, 44);
    assert!(text.contains("Keys"), "{text}");
}

/// An app whose appearance comes from an isolated bcode setup in `dir`,
/// where bcode's saved palette is nord and bdag has no choice of its own.
fn app_with_appearance(dir: &std::path::Path) -> App {
    let palettes = dir.join("palettes");
    std::fs::create_dir_all(&palettes).unwrap();
    for (id, text) in bdag_theme::bcode::builtin_palettes() {
        std::fs::write(palettes.join(format!("{id}.toml")), text).unwrap();
    }
    let state = dir.join("tui.toml");
    bcode_config_layers::user_state::save_tui_appearance(
        &state,
        &bcode_config_layers::user_state::SavedTuiAppearance {
            theme: Some("nord".to_owned()),
            profile: None,
        },
    )
    .unwrap();
    let mut sources = bcode_tui_theme::appearance::AppearanceSources {
        user_config_dir: dir.join("config"),
        project_root: dir.join("project"),
        ..Default::default()
    };
    sources.configured.paths = vec![palettes];
    sources.saved.theme = Some("nord".to_owned());
    let mut l = launch("staging");
    l.appearance = Some(crate::appearance::Appearance::with_sources(sources, state));
    let mut app = App::new(l);
    app.client = None;
    app
}

fn saved_app_appearance(
    dir: &std::path::Path,
) -> bcode_config_layers::user_state::SavedAppAppearance {
    bcode_config_layers::user_state::SavedAppAppearance::load(&dir.join("tui.toml"), "bdag")
        .unwrap()
}

#[test]
fn appearance_follows_bcode_and_previews_live() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_appearance(dir.path());
    assert_eq!(app.theme.name, "nord", "follows bcode's saved palette");
    let _ = app.on_event(&ch('T'));
    let text = screen(&mut app, 160, 44);
    assert!(text.contains("Follow Bcode"), "{text}");
    assert!(text.contains("bdag Vault"), "{text}");
    assert!(text.contains("follows Bcode"), "{text}");
    // Moving restyles at once; escape restores.
    let _ = app.on_event(&key(KeyCode::Down));
    let _ = app.on_event(&key(KeyCode::Down));
    assert_ne!(app.theme.name, "nord");
    let _ = app.on_event(&key(KeyCode::Escape));
    assert!(app.modal.is_none());
    assert_eq!(app.theme.name, "nord");
    assert_eq!(saved_app_appearance(dir.path()).app, None);
}

#[test]
fn appearance_enter_saves_bdags_own_choice() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_appearance(dir.path());
    let _ = app.on_event(&ch('T'));
    for _ in 0..80 {
        if app.theme.name == "bdag-midnight" {
            break;
        }
        let _ = app.on_event(&key(KeyCode::Down));
    }
    assert_eq!(app.theme.name, "bdag-midnight");
    let _ = app.on_event(&key(KeyCode::Enter));
    assert!(app.modal.is_none());
    let saved = saved_app_appearance(dir.path());
    assert_eq!(
        saved.app.and_then(|a| a.theme).as_deref(),
        Some("bdag-midnight")
    );
    assert_eq!(
        saved.bcode.theme.as_deref(),
        Some("nord"),
        "bcode's choice is untouched"
    );

    // Follow Bcode again.
    let _ = app.on_event(&ch('T'));
    let _ = app.on_event(&ch('f'));
    let _ = app.on_event(&key(KeyCode::Enter));
    assert_eq!(app.theme.name, "nord");
    assert_eq!(saved_app_appearance(dir.path()).app, None);
}

#[test]
fn appearance_picker_mouse() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_appearance(dir.path());
    let _ = app.on_event(&ch('T'));
    let _ = screen(&mut app, 160, 44);
    let (rows, contrast) = {
        let regions = app.regions.borrow();
        let find = |k| *regions.lists.iter().find(|l| l.kind == k).unwrap();
        (
            find(crate::state::ListKind::Appearance),
            find(crate::state::ListKind::Contrast),
        )
    };
    // Row 3 is a palette (0 follow, 1 heading, 2.. palettes).
    click(
        &mut app,
        bmux_tui::geometry::Rect::new(rows.rect.x, rows.rect.y + 3, 4, 1),
    );
    let previewed = app.theme.name;
    assert_ne!(previewed, "nord");
    // The wheel steps the cursor.
    let _ = app.on_event(&wheel_at(true, rows.rect.x + 2, rows.rect.y + 3));
    assert_ne!(app.theme.name, previewed);
    // A click on a contrast row focuses it.
    forget_click(&mut app);
    click(
        &mut app,
        bmux_tui::geometry::Rect::new(contrast.rect.x, contrast.rect.y, 4, 1),
    );
    let Some(Modal::Appearance(picker)) = &app.modal else {
        panic!("picker");
    };
    assert!(picker.model.contrast().focus().is_some());
    // A click outside cancels.
    forget_click(&mut app);
    let _ = app.on_event(&click_at(0, 43));
    assert!(app.modal.is_none());
    assert_eq!(app.theme.name, "nord");
}

#[test]
#[ignore = "reads the real bcode configuration"]
fn live_appearance_loads() {
    let appearance = crate::appearance::Appearance::load(None);
    println!("theme: {}", appearance.theme().name);
    println!("diagnostics: {:?}", appearance.diagnostics);
    let picker = bcode_tui_theme::picker::app::AppPicker::open("bdag", &appearance.live, |p| {
        p.display().to_string()
    });
    println!("rows: {}", picker.rows().len());
    println!("mode: {}", picker.mode_label());
}

fn ctrl_key(c: char) -> Event {
    Event::Key(KeyStroke {
        key: KeyCode::Char(c),
        modifiers: Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        },
    })
}

fn chord(app: &mut App, c: char) {
    let _ = app.on_event(&ctrl_key('w'));
    let _ = app.on_event(&ch(c));
    let _ = screen(app, 160, 44);
}

fn pane_width(app: &App, pane: crate::panes::PaneId) -> u16 {
    app.panes.frame(pane).map_or(0, |f| f.rect.width)
}

#[test]
fn assets_screen_has_three_panes_with_controls_on_the_focused_one() {
    use crate::panes::PaneId;
    let mut app = app_with_data("staging");
    let text = screen(&mut app, 160, 44);
    for pane in [PaneId::Sidebar, PaneId::Assets, PaneId::AssetDetail] {
        assert!(pane_width(&app, pane) > 0, "{pane:?}\n{text}");
    }
    assert!(
        text.contains("┤ ▾ ⤢ ├"),
        "the list has no close control\n{text}"
    );
    assert_eq!(
        text.matches('┤').count(),
        1,
        "only the focused pane shows controls\n{text}"
    );
    let title_row = text.lines().nth(usize::from(app.panes.body.y)).unwrap();
    let assets = app.panes.frame(PaneId::Assets).unwrap().rect;
    let controls = title_row.chars().position(|c| c == '┤').unwrap();
    assert!(
        (usize::from(assets.x)..usize::from(assets.right())).contains(&controls),
        "{text}"
    );
}

#[test]
fn maximize_by_chord_and_by_double_clicking_a_title() {
    use crate::panes::PaneId;
    let mut app = app_with_data("staging");
    let _ = screen(&mut app, 160, 44);
    chord(&mut app, 'o');
    assert_eq!(pane_width(&app, PaneId::Assets), 160);
    assert_eq!(pane_width(&app, PaneId::AssetDetail), 0);
    chord(&mut app, 'o');
    assert!(pane_width(&app, PaneId::AssetDetail) > 0);

    let detail = app.panes.frame(PaneId::AssetDetail).unwrap().rect;
    let title = bmux_tui::geometry::Rect::new(detail.x + 1, detail.y, detail.width - 2, 1);
    click(&mut app, title);
    assert_eq!(
        app.focus,
        Focus::Detail,
        "a click on a title focuses the pane"
    );
    click(&mut app, title);
    assert_eq!(
        pane_width(&app, PaneId::AssetDetail),
        160,
        "a double click maximizes"
    );
}

#[test]
fn minimize_to_a_strip_and_restore_by_clicking_it() {
    use crate::panes::PaneId;
    let mut app = app_with_data("staging");
    let _ = screen(&mut app, 160, 44);
    let detail = app.panes.frame(PaneId::AssetDetail).unwrap().rect;
    click(
        &mut app,
        bmux_tui::geometry::Rect::new(detail.x + 3, detail.y + 3, 1, 1),
    );
    chord(&mut app, 'z');
    let strip = app.panes.frame(PaneId::AssetDetail).unwrap();
    assert!(strip.shape.minimized(), "{strip:?}");
    assert!(strip.rect.width < 8);
    assert_eq!(app.focus, Focus::List, "focus leaves a minimized pane");
    forget_click(&mut app);
    click(&mut app, strip.rect);
    assert!(
        !app.panes
            .frame(PaneId::AssetDetail)
            .unwrap()
            .shape
            .minimized()
    );
}

#[test]
fn close_and_reopen_through_the_layout_menu() {
    use crate::panes::PaneId;
    let mut app = app_with_data("staging");
    let _ = screen(&mut app, 160, 44);
    chord(&mut app, 'c');
    assert!(
        app.toasts
            .iter()
            .any(|t| t.text.contains("can't be closed"))
    );
    assert!(pane_width(&app, PaneId::Assets) > 0);

    let detail = app.panes.frame(PaneId::AssetDetail).unwrap().rect;
    click(
        &mut app,
        bmux_tui::geometry::Rect::new(detail.x + 3, detail.y + 3, 1, 1),
    );
    chord(&mut app, 'c');
    assert_eq!(pane_width(&app, PaneId::AssetDetail), 0);
    assert!(app.panes.is_closed(PaneId::AssetDetail));

    chord(&mut app, 'r');
    let text = screen(&mut app, 160, 44);
    assert!(
        text.contains("Asset detail") && text.contains("closed"),
        "{text}"
    );
    let _ = app.on_event(&key(KeyCode::Down));
    let _ = app.on_event(&key(KeyCode::Enter));
    let _ = app.on_event(&key(KeyCode::Escape));
    let _ = screen(&mut app, 160, 44);
    assert!(pane_width(&app, PaneId::AssetDetail) > 0);
}

#[test]
fn enter_opens_a_closed_detail() {
    use crate::panes::PaneId;
    let mut app = app_with_data("staging");
    let _ = app.panes.layout.get_mut().close(&PaneId::AssetDetail);
    let _ = screen(&mut app, 160, 44);
    assert_eq!(pane_width(&app, PaneId::AssetDetail), 0);
    let _ = app.on_event(&key(KeyCode::Enter));
    let _ = screen(&mut app, 160, 44);
    assert!(pane_width(&app, PaneId::AssetDetail) > 0);
}

#[test]
fn dragging_a_divider_resizes_and_is_saved() {
    use crate::panes::PaneId;
    use bmux_tui::event::{MouseButton, MouseEventKind};
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state.toml");
    let mut app = app_with_data("staging");
    app.panes = crate::panes::Panes::new(Some(state.clone()));
    let _ = screen(&mut app, 160, 44);
    let before = pane_width(&app, PaneId::Assets);
    // Between the list and the detail.
    let divider = app.panes.dividers()[1];
    let at = |kind, x| {
        Event::Mouse(bmux_tui::event::MouseEvent::new(
            kind,
            bmux_tui::geometry::Point::new(x, divider.y + 5),
        ))
    };
    let _ = app.on_event(&at(MouseEventKind::Down(MouseButton::Left), divider.x));
    let _ = app.on_event(&at(MouseEventKind::Drag(MouseButton::Left), divider.x - 10));
    let _ = app.on_event(&at(MouseEventKind::Up(MouseButton::Left), divider.x - 10));
    let _ = screen(&mut app, 160, 44);
    assert_eq!(pane_width(&app, PaneId::Assets), before - 10);

    // Saved, and restored by a new session.
    let text = std::fs::read_to_string(&state).unwrap();
    let saved: toml::Table = toml::from_str(&text).unwrap();
    assert!(saved.contains_key("layout"), "{text}");
    let mut again = app_with_data("staging");
    again.panes = crate::panes::Panes::restored(&crate::session::read(&state), None);
    let _ = screen(&mut again, 160, 44);
    assert_eq!(pane_width(&again, PaneId::Assets), before - 10);
}

/// Dock the assets sidebar under the list, so that one pane is above another.
fn dock_sidebar_below(app: &mut App) {
    use crate::panes::PaneId;
    use bmux_tui_components::panel_layout::{Direction, Target};
    let _ = screen(app, 160, 44);
    let target = Target::Edge {
        of: PaneId::Assets,
        side: Direction::Down,
    };
    let layout = app.panes.layout.get_mut();
    layout.move_panel(&PaneId::Sidebar, &target).unwrap();
    let _ = layout.drain_events();
    let _ = screen(app, 160, 44);
}

#[test]
fn the_title_of_a_lower_pane_is_its_own() {
    use crate::panes::PaneId;
    let mut app = app_with_data("staging");
    dock_sidebar_below(&mut app);
    let rect = |app: &App| app.panes.frame(PaneId::Sidebar).unwrap().rect;
    let lower = rect(&app);
    assert!(lower.y > app.panes.frame(PaneId::Assets).unwrap().rect.y);
    // Pressing it takes hold of the pane, not of the divider above it.
    let title = bmux_tui::geometry::Rect::new(lower.x + 1, lower.y, 6, 1);
    click(&mut app, title);
    assert_eq!(app.focus, Focus::Sidebar);
    click(&mut app, title);
    assert_eq!(rect(&app).height, app.panes.body.height, "it maximizes");
}

#[test]
fn a_dragged_pane_shows_where_it_would_go_over_what_is_there() {
    use crate::panes::PaneId;
    use bmux_tui::event::{MouseButton, MouseEventKind};
    use bmux_tui::geometry::{Point, Rect};
    let mut app = app_with_data("staging");
    let _ = screen(&mut app, 160, 44);
    let from = app.panes.frame(PaneId::AssetDetail).unwrap().rect;
    let to = app.panes.frame(PaneId::Assets).unwrap().rect;
    let drag = |app: &mut App, kind, x, y| {
        let event = bmux_tui::event::MouseEvent::new(kind, Point::new(x, y));
        let _ = app.on_event(&Event::Mouse(event));
        let _ = screen(app, 160, 44);
    };
    let left = MouseButton::Left;
    // Over a row of the list, which paints its own background.
    let rows = |app: &App| {
        let regions = app.regions.borrow();
        let kind = crate::state::ListKind::Assets;
        regions.lists.iter().find(|l| l.kind == kind).unwrap().rect
    };
    let middle = (to.x + to.width / 2, rows(&app).y + 1);
    drag(&mut app, MouseEventKind::Down(left), from.x + 2, from.y);
    drag(&mut app, MouseEventKind::Drag(left), from.x - 4, from.y + 4);
    drag(&mut app, MouseEventKind::Drag(left), middle.0, middle.1);

    let mut buffer = bmux_tui::buffer::Buffer::empty(Rect::new(0, 0, 160, 44));
    let mut frame = bmux_tui::frame::Frame::new(&mut buffer);
    crate::view::render(&mut app, &mut bmux_tui::paint::PaintCx::new(&mut frame));
    let marked = Some(bdag_theme::color(app.theme.selection));
    let marked_cells = (to.x + 2..to.right() - 2)
        .filter(|x| {
            let cell = buffer.get(Point::new(*x, middle.1)).unwrap();
            cell.style.bg == marked
        })
        .count();
    assert!(marked_cells > usize::from(to.width) / 2, "{marked_cells}");
}

#[test]
fn narrow_terminals_show_the_focused_pane() {
    use crate::panes::PaneId;
    let mut app = app_with_data("staging");
    let _ = screen(&mut app, 80, 30);
    assert_eq!(pane_width(&app, PaneId::Assets), 80);
    assert_eq!(pane_width(&app, PaneId::AssetDetail), 0);
    let _ = app.on_event(&key(KeyCode::Enter));
    let _ = screen(&mut app, 80, 30);
    assert_eq!(pane_width(&app, PaneId::AssetDetail), 80);
}

fn mouse_with(
    kind: bmux_tui::event::MouseEventKind,
    x: u16,
    y: u16,
    ctrl: bool,
    alt: bool,
) -> Event {
    Event::Mouse(
        bmux_tui::event::MouseEvent::new(kind, bmux_tui::geometry::Point::new(x, y))
            .with_modifiers(bmux_tui::event::MouseModifiers {
                shift: false,
                alt,
                ctrl,
            }),
    )
}

/// Press and release at a cell, with modifiers.
fn modified_click(app: &mut App, x: u16, y: u16, ctrl: bool, alt: bool) {
    use bmux_tui::event::{MouseButton, MouseEventKind};
    let _ = app.on_event(&mouse_with(
        MouseEventKind::Down(MouseButton::Left),
        x,
        y,
        ctrl,
        alt,
    ));
    let _ = app.on_event(&mouse_with(
        MouseEventKind::Up(MouseButton::Left),
        x,
        y,
        ctrl,
        alt,
    ));
    app.last_click = None;
    let _ = screen(app, 160, 44);
}

fn graph_index(app: &App, key: &str) -> usize {
    app.graph().unwrap().index(&AssetKey::parse(key)).unwrap()
}

fn marked_keys(app: &App) -> Vec<String> {
    let mut keys = app.marked_keys();
    keys.sort();
    keys
}

/// The graph at reading zoom, every node laid out on screen-sized canvas.
fn graph_app() -> App {
    let mut app = app_with_big_graph();
    let _ = app.on_event(&ch('V'));
    let _ = screen(&mut app, 160, 44);
    app
}

/// The screen cell at the middle of `key`'s node, centering the camera on it.
fn node_cell(app: &mut App, key: &str) -> (u16, u16) {
    let index = graph_index(app, key);
    let layout = app.assets.graph.layout.clone().unwrap();
    let pos = layout.position(index).unwrap();
    let zoom = app.assets.graph.plane.camera().zoom;
    app.assets.graph.focus(pos, Some(zoom));
    app.assets.graph.plane.settle();
    let _ = screen(app, 160, 44);
    let (x, y) = layout.center(pos);
    let (sx, sy) = app.assets.graph.plane.to_screen(x, y);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let cell = (sx as u16, sy as u16);
    cell
}

#[test]
fn keys_build_and_clear_a_selection_in_the_list() {
    let mut app = app_with_big_graph();
    let _ = screen(&mut app, 160, 44);
    let _ = app.on_event(&ch(' '));
    let _ = app.on_event(&key(KeyCode::Down));
    let _ = app.on_event(&key(KeyCode::Down));
    let _ = app.on_event(&ch(' '));
    assert_eq!(app.assets.marked.len(), 2);
    // A range from the anchor (the last toggled row) down two rows.
    let _ = app.on_event(&key(KeyCode::Down));
    let _ = app.on_event(&key(KeyCode::Down));
    let _ = app.on_event(&ch('S'));
    assert_eq!(app.assets.marked.len(), 4);
    let text = screen(&mut app, 160, 44);
    assert!(text.contains("✓ 4 selected"), "{text}");
    let _ = app.on_event(&key(KeyCode::Escape));
    assert!(app.assets.marked.is_empty());
}

#[test]
fn lineage_keys_and_show_only() {
    let mut app = app_with_big_graph();
    let _ = app.go(Target::Asset {
        key: "gold/revenue".to_owned(),
    });
    let _ = screen(&mut app, 160, 44);
    let _ = app.on_event(&ch('{'));
    let keys = marked_keys(&app);
    assert!(keys.contains(&"gold/revenue".to_owned()));
    assert!(keys.contains(&"bronze/eu/orders_raw".to_owned()));
    assert!(keys.contains(&"dims/calendar".to_owned()));
    assert!(!keys.contains(&"reports/board_pack".to_owned()));
    let _ = app.on_event(&ch('O'));
    assert_eq!(app.assets.visible.len(), keys.len());
}

#[test]
fn materializing_a_selection_confirms_one_run() {
    let mut app = app_with_big_graph();
    app.assets.marked.insert(graph_index(&app, "gold/revenue"));
    app.assets
        .marked
        .insert(graph_index(&app, "reports/board_pack"));
    let _ = screen(&mut app, 160, 44);
    let _ = app.on_event(&ch('m'));
    let Some(Modal::Confirm(confirm)) = &app.modal else {
        panic!("confirm: {:?}", app.toasts);
    };
    assert_eq!(confirm.title, "Materialize 2 assets");
}

#[test]
fn partitioned_selections_choose_partitions_in_the_dialog() {
    use PartitionState::{Materialized as M, Missing as X};
    let mut app = app_with_big_graph();
    for key in ["silver/eu/orders", "silver/eu/payments", "dims/calendar"] {
        app.assets.marked.insert(graph_index(&app, key));
    }
    let _ = screen(&mut app, 160, 44);
    let _ = app.on_event(&ch('m'));
    assert!(matches!(app.modal, Some(Modal::Launch(_))));
    load_launch(
        &mut app,
        vec![
            daily_space("silver/eu/orders", &[M, M, X, X]),
            daily_space("silver/eu/payments", &[M, X, M, M]),
        ],
    );
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("1 asset is unpartitioned"), "{frame}");
    // Type a range; Enter applies it, Enter again launches.
    let _ = app.on_event(&ch('/'));
    for c in "2026-11-02..".chars() {
        let _ = app.on_event(&ch(c));
    }
    let _ = app.on_event(&key(KeyCode::Enter));
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("3 chosen"), "{frame}");
    // Missing in either asset counts.
    assert!(frame.contains("→ backfill · 3 partitions"), "{frame}");
    let _ = app.on_event(&key(KeyCode::Enter));
    let Some(Modal::Confirm(confirm)) = &app.modal else {
        panic!("confirm: {:?}", app.toasts);
    };
    assert!(
        confirm
            .lines
            .iter()
            .any(|l| l.contains("2026-11-02 … 2026-11-04")),
        "{:?}",
        confirm.lines
    );
    assert!(
        confirm
            .lines
            .iter()
            .any(|l| l.contains("1 asset runs once")),
        "{:?}",
        confirm.lines
    );
}

#[test]
fn list_mouse_selection() {
    use bmux_tui::event::{MouseButton, MouseEventKind};
    let mut app = app_with_big_graph();
    let _ = screen(&mut app, 160, 44);
    let list = *app
        .regions
        .borrow()
        .lists
        .iter()
        .find(|l| l.kind == crate::state::ListKind::Assets)
        .unwrap();
    let x = list.rect.x + 4;
    let row = |i: u16| list.rect.y + i;
    modified_click(&mut app, x, row(1), true, false);
    modified_click(&mut app, x, row(3), true, false);
    assert_eq!(app.assets.marked.len(), 2, "ctrl+click toggles");
    modified_click(&mut app, x, row(3), true, false);
    assert_eq!(app.assets.marked.len(), 1, "and toggles back");
    // alt+click: the rows from the anchor (row 3) to row 6.
    modified_click(&mut app, x, row(6), false, true);
    assert_eq!(app.assets.marked.len(), 5);
    // ctrl+drag over rows 8..=10 toggles them.
    let _ = app.on_event(&mouse_with(
        MouseEventKind::Down(MouseButton::Left),
        x,
        row(8),
        true,
        false,
    ));
    let _ = app.on_event(&mouse_with(
        MouseEventKind::Drag(MouseButton::Left),
        x,
        row(10),
        true,
        false,
    ));
    let _ = app.on_event(&mouse_with(
        MouseEventKind::Up(MouseButton::Left),
        x,
        row(10),
        true,
        false,
    ));
    assert_eq!(app.assets.marked.len(), 8);
    // A plain click starts over.
    modified_click(&mut app, x, row(0), false, false);
    assert!(app.assets.marked.is_empty());
}

#[test]
fn graph_mouse_selection() {
    use bmux_tui::event::{MouseButton, MouseEventKind};
    let mut app = graph_app();
    {
        let mut t = app.assets.graph.plane.target();
        t.zoom = 0.3;
        app.assets.graph.plane.set_target(t);
    }
    app.assets.graph.plane.settle();
    let _ = screen(&mut app, 160, 44);
    let (x, y) = node_cell(&mut app, "gold/revenue");
    modified_click(&mut app, x, y, true, false);
    assert_eq!(marked_keys(&app), ["gold/revenue"]);
    // alt+click on an upstream asset: everything on the paths between.
    let (x, y) = node_cell(&mut app, "bronze/eu/orders_raw");
    modified_click(&mut app, x, y, false, true);
    assert_eq!(
        marked_keys(&app),
        [
            "bronze/eu/orders_raw",
            "gold/orders_global",
            "gold/revenue",
            "silver/eu/orders",
        ]
    );
    // A plain click selects one and clears the rest.
    modified_click(&mut app, x, y, false, false);
    assert!(app.assets.marked.is_empty());
    // ctrl+drag a region around one node toggles it (and does not pan).
    let (x, y) = node_cell(&mut app, "reports/board_pack");
    let camera = app.assets.graph.plane.camera();
    let _ = app.on_event(&mouse_with(
        MouseEventKind::Down(MouseButton::Left),
        x - 2,
        y - 1,
        true,
        false,
    ));
    let _ = app.on_event(&mouse_with(
        MouseEventKind::Drag(MouseButton::Left),
        x + 2,
        y + 1,
        true,
        false,
    ));
    let text = screen(&mut app, 160, 44);
    assert!(text.contains('┌'), "the region is drawn\n{text}");
    let _ = app.on_event(&mouse_with(
        MouseEventKind::Up(MouseButton::Left),
        x + 2,
        y + 1,
        true,
        false,
    ));
    assert_eq!(marked_keys(&app), ["reports/board_pack"]);
    assert_eq!(app.assets.graph.plane.camera(), camera);
    let text = screen(&mut app, 160, 44);
    assert!(text.contains("✓ 1 selected"), "{text}");
}

/// An app whose `[keys]` table is `toml`.
fn app_with_keys(toml_text: &str) -> App {
    let mut l = launch("staging");
    l.config.keys = toml::from_str(toml_text).unwrap();
    let mut app = App::new(l);
    app.client = None;
    let nodes = with_reverse_edges(vec![
        node("raw/orders", "sales", "analytics", &[], false),
        node("gold/revenue", "sales", "analytics", &["raw/orders"], false),
    ]);
    let _ = app.on_message(Msg::Graph(Ok(nodes)));
    app
}

#[test]
fn configured_keys_rebind_unbind_and_show_everywhere() {
    let mut app = app_with_keys(
        r#"
        [assets]
        x = "materialize"
        [global]
        "ctrl+w m" = "pane-maximize"
        "#,
    );
    let text = screen(&mut app, 160, 44);
    assert!(
        text.contains(" x  materialize"),
        "the hint shows the bound key\n{text}"
    );
    let _ = app.on_event(&ch('m'));
    assert!(app.modal.is_none(), "m no longer materializes");
    let _ = app.on_event(&ch('x'));
    assert!(matches!(app.modal, Some(Modal::Confirm(_))), "x does");
    let _ = app.on_event(&key(KeyCode::Escape));

    // Help and the palette show the binding.
    let help = crate::view::modals::help_lines(&app.keymap);
    assert!(help.iter().any(|l| matches!(
        l,
        crate::view::modals::HelpLine::Row(keys, what)
            if keys == "x" && *what == crate::keymap::Action::Materialize.label()
    )));
    let _ = app.on_event(&ch(':'));
    for c in "materialize".chars() {
        let _ = app.on_event(&ch(c));
    }
    let Some(Modal::Palette { items, .. }) = &app.modal else {
        panic!("palette");
    };
    assert_eq!(items[0].key.as_deref(), Some("x"));
    let _ = app.on_event(&key(KeyCode::Escape));

    // A configured sequence.
    let _ = screen(&mut app, 160, 44);
    let _ = app.on_event(&ctrl_key('w'));
    let text = screen(&mut app, 160, 44);
    assert!(
        text.contains(" m  maximize"),
        "pending sequences list their continuations\n{text}"
    );
    let _ = app.on_event(&ch('m'));
    let _ = screen(&mut app, 160, 44);
    assert_eq!(pane_width(&app, crate::panes::PaneId::Assets), 160);
}

#[test]
fn unbinding_hides_the_hint_and_bad_tables_fall_back() {
    let mut app = app_with_keys("[assets]\nV = \"\"\n");
    let text = screen(&mut app, 160, 44);
    assert!(
        !text.contains("graph"),
        "an unbound action has no hint\n{text}"
    );
    let _ = app.on_event(&ch('V'));
    assert!(!app.graph_active());

    let app = app_with_keys("[assets]\nx = \"fly\"\n");
    assert!(
        app.toasts.iter().any(|t| t.text.contains("no such action")),
        "{:?}",
        app.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );
    assert_eq!(
        app.keymap
            .key(crate::keymap::Action::Materialize)
            .as_deref(),
        Some("m")
    );
}

#[test]
fn printable_keys_type_into_text_boxes_even_when_bound() {
    let mut app = app_with_keys("");
    let _ = screen(&mut app, 160, 44);
    let _ = app.on_event(&ch('/'));
    for c in "q1:r?".chars() {
        let _ = app.on_event(&ch(c));
    }
    assert_eq!(app.assets.filter.value(), "q1:r?");
    assert_eq!(app.tab, Screen::Assets);
    // Editing actions still work there, and ctrl+c always quits.
    let _ = app.on_event(&key(KeyCode::Backspace));
    assert_eq!(app.assets.filter.value(), "q1:r");
    assert!(app.on_event(&ctrl_key('c')).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn one_banner_while_unreachable_then_recovery() {
    use bdag_client::ClientError;
    use bdag_client::testing::Canned;
    let canned = Canned::new();
    let client = bdag_client::Client::new(std::sync::Arc::new(canned.clone()));
    let mut app = app_with_data("staging");
    app.client = Some(client.clone());
    canned.set(
        "Version",
        Err(ClientError::Network("connection refused".into())),
    );
    let _ = client.version().await;
    let _ = app.on_tick();
    let text = screen(&mut app, 160, 44);
    assert!(text.contains("DISCONNECTED"), "{text}");
    assert!(text.contains("retrying in 2s"), "{text}");
    assert!(text.contains("connection refused"), "{text}");
    // Nothing else is asked while unreachable.
    let attention = bdag_client::feeds::Attention::new(std::time::Duration::from_secs(5));
    app.feeds.locations = Some(attention);
    app.pay_attention();
    let looking = |app: &App| app.feeds.locations.as_ref().unwrap().is_looking();
    assert!(!looking(&app));

    canned.set("Version", Ok(serde_json::json!({"version": "1.13.26"})));
    let _ = client.version().await;
    let _ = app.on_tick();
    app.pay_attention();
    assert!(app.offline.is_none() && looking(&app));
    assert!(app.toasts.iter().any(|t| t.text.contains("Reconnected")));
    let text = screen(&mut app, 160, 44);
    assert!(!text.contains("DISCONNECTED"), "{text}");
}

#[test]
fn feeds_hear_who_is_looking_and_statuses_age_out() {
    let mut app = app_with_data("staging");
    let _ = screen(&mut app, 160, 44);
    let attention = || {
        let minute = std::time::Duration::from_mins(1);
        Some(bdag_client::feeds::Attention::new(minute))
    };
    app.feeds.locations = attention();
    app.feeds.backfills = attention();
    let looking = |app: &mut App| {
        app.pay_attention();
        let feeds = [&app.feeds.locations, &app.feeds.backfills];
        feeds.map(|f| f.as_ref().unwrap().is_looking())
    };
    assert_eq!(looking(&mut app), [true, false], "only what is on screen");
    let _ = app.on_event(&Event::Focus(bmux_tui::event::FocusEvent::Lost));
    assert_eq!(
        looking(&mut app),
        [false, false],
        "nobody in the background"
    );
    let _ = app.on_event(&Event::Focus(bmux_tui::event::FocusEvent::Gained));
    app.tab = Screen::Backfills;
    assert_eq!(looking(&mut app), [true, true]);
    app.modal = Some(Modal::Help { scroll: 0 });
    assert_eq!(looking(&mut app), [false, false], "lists hold still");
    app.modal = None;
    app.tab = Screen::Assets;

    // A periodic refresh keeps fresh statuses; an explicit one refetches.
    let key = AssetKey::parse("bronze/eu/orders/orders_raw");
    let earlier = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_secs(5))
        .unwrap();
    app.latest_requested.insert(key.clone(), earlier);
    let _ = app.reload_current();
    assert_eq!(
        app.latest_requested[&key], earlier,
        "still fresh: not refetched"
    );
    let _ = app.on_event(&ch('r'));
    assert!(app.latest_requested[&key] > earlier, "refetched");
}

#[test]
fn a_small_selection_lays_out_while_typing_and_keeps_the_selection_in_place() {
    let mut app = graph_app();
    let _ = app.go(Target::Asset {
        key: "gold/revenue".to_owned(),
    });
    let _ = screen(&mut app, 160, 44);
    let before = node_cell(&mut app, "gold/revenue");
    let built = app.assets.graph.built_for.clone();
    let _ = app.on_event(&ch('/'));
    for c in "gold".chars() {
        let _ = app.on_event(&ch(c));
    }
    // Small enough to lay out inline: no wait for a pause.
    assert_ne!(app.assets.graph.built_for, built, "laid out while typing");
    let _ = screen(&mut app, 160, 44);
    let layout = app.assets.graph.layout.clone().unwrap();
    let pos = layout.position(graph_index(&app, "gold/revenue")).unwrap();
    let (x, y) = layout.center(pos);
    let (sx, sy) = app.assets.graph.plane.to_screen(x, y);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let after = (sx as u16, sy as u16);
    assert_eq!(after, before, "the selection stays where it was");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs network access to a Dagster env"]
async fn live_subscriptions() {
    let env = std::env::var("BDAG_PREVIEW_ENV").ok();
    let app = App::new(live_launch(env.as_deref()));
    let client = app.client.clone().expect("client");
    assert!(client.has_live());
    let runs = client
        .runs(&bdag_client::RunsFilter::default(), None, 5)
        .await
        .expect("runs");
    let run = &runs[0];
    println!("run {} ({:?})", run.run_id, run.status);
    let mut stream = client
        .run_logs_live(&run.run_id, None)
        .await
        .expect("subscribe");
    let first = tokio::time::timeout(std::time::Duration::from_secs(20), stream.next())
        .await
        .expect("a message within 20s")
        .expect("open")
        .expect("decoded");
    println!(
        "first batch: {} events, cursor {}",
        first.events.len(),
        first.cursor
    );
    assert_ne!(first.events.len(), 0);
    let _locations = client
        .locations_live()
        .await
        .expect("locations subscription");
    println!("locations subscription open");

    // Output is pushed for a step that has any.
    let captured = first.events.iter().find_map(|e| e.file_key.clone());
    let Some(file) = captured.or_else(|| first.events.iter().find_map(|e| e.step_key.clone()))
    else {
        println!("no step yet: output not checked");
        return;
    };
    let mut output = client
        .captured_logs_live(&run.run_id, &file)
        .await
        .expect("output subscription");
    let pushed = tokio::time::timeout(std::time::Duration::from_secs(20), output.next()).await;
    println!("output push for {file}: {pushed:?}");
    assert!(matches!(pushed, Ok(Some(Ok(())))));
}

#[test]
fn unchanged_polls_skip_the_redraw_and_repeat_errors_do_not_toast() {
    use bmux_tui_runtime::Invalidation;
    let mut app = app_with_data("staging");
    let same = app.runs.list.data.clone().unwrap();
    let update = app.on_message(Msg::Runs(Ok(same.clone())));
    assert_eq!(update.invalidation, Invalidation::None);
    let mut changed = same;
    changed[1].status = RunStatus::Success;
    let update = app.on_message(Msg::Runs(Ok(changed)));
    assert_ne!(update.invalidation, Invalidation::None);

    let _ = app.on_message(Msg::Runs(Err("boom".to_owned())));
    let toasts = app.toasts.len();
    let update = app.on_message(Msg::Runs(Err("boom".to_owned())));
    assert_eq!(update.invalidation, Invalidation::None);
    assert_eq!(app.toasts.len(), toasts);
}

#[test]
fn unhealthy_assets_are_marked_and_the_overview_explains_why() {
    use bdag_client::models::{
        AssetCheck, AssetHealth, AssetLatestInfo, CheckCounts, CheckEvaluation, CheckExecution,
        CheckStatus, Freshness, HealthStatus, StaleStatus,
    };
    let mut app = app_with_data("staging");
    let key = AssetKey::parse("silver/eu/orders/orders_daily");
    let info: AssetLatestInfo = serde_json::from_value(json!({
        "assetKey": {"path": key.path}, "unstartedRunIds": [], "inProgressRunIds": []
    }))
    .unwrap();
    let info = AssetLatestInfo {
        health: Some(AssetHealth {
            asset_health: HealthStatus::Degraded,
            asset_checks_status: HealthStatus::Degraded,
            freshness_status: HealthStatus::Degraded,
            asset_checks_status_metadata: Some(CheckCounts {
                num_failed_checks: 1,
                total_num_checks: 2,
                ..CheckCounts::default()
            }),
            ..AssetHealth::default()
        }),
        ..info
    };
    let _ = app.on_message(Msg::Latest(vec![key.clone()], Ok(vec![info])));
    let _ = app.go(Target::Asset {
        key: key.to_slash(),
    });
    let _ = app.on_message(Msg::AssetDetail(
        key,
        Ok(bdag_client::AssetDetail {
            stale: Some(StaleStatus::Stale),
            freshness: Freshness {
                policy: Some("within 2h".to_owned()),
                minutes_late: Some(30.0),
            },
            checks: vec![AssetCheck {
                name: "row_count".to_owned(),
                description: None,
                blocking: true,
                execution_for_latest_materialization: Some(CheckExecution {
                    run_id: "r".to_owned(),
                    status: CheckStatus::Failed,
                    timestamp: 1.0,
                    evaluation: Some(CheckEvaluation {
                        severity: "ERROR".to_owned(),
                        description: Some("0 rows".to_owned()),
                    }),
                }),
            }],
            ..bdag_client::AssetDetail::default()
        }),
    ));
    let text = screen(&mut app, 180, 50);
    assert!(text.contains("○!silver/eu/orders/orders_daily"), "{text}");
    assert!(
        text.contains("degraded · checks 1/2 failing · overdue"),
        "{text}"
    );
    assert!(text.contains("stale"), "{text}");
    assert!(text.contains("30m 00s late within 2h"), "{text}");
    assert!(text.contains("✗ row_count blocking · 0 rows"), "{text}");
    // The health filter finds it.
    app.assets.filter.set("health:unhealthy");
    let _ = app.recompute_assets();
    assert_eq!(app.assets.visible.len(), 1);
}

#[test]
fn groups_fold_into_one_node_and_find_unfolds_to_the_asset() {
    let mut app = graph_app();
    let all = app.assets.graph.layout.as_ref().unwrap().nodes.len();
    let target = graph_index(&app, "silver/us/payments");
    let _ = app.go_to_asset(target);
    // z folds the cursor's group ("clean" in us): one node for five assets.
    let _ = app.on_event(&ch('z'));
    let layout = app.assets.graph.layout.clone().unwrap();
    assert_eq!(layout.nodes.len(), all - 4);
    let fold = layout.position(target).unwrap();
    assert_eq!(layout.folds[&fold].members.len(), 5);
    let text = screen(&mut app, 160, 44);
    assert!(text.contains("▣ clean"), "{text}");
    assert!(text.contains("5 assets"), "{text}");
    assert!(
        text.contains("42 assets · ") && text.contains("1 folded"),
        "{text}"
    );
    // Enter on a folded node unfolds it.
    let _ = app.on_event(&key(KeyCode::Enter));
    assert_eq!(app.assets.graph.layout.as_ref().unwrap().nodes.len(), all);

    // shift+z folds every group; find (ctrl+f) unfolds the one it goes to.
    let _ = app.on_event(&ch('Z'));
    let groups = app.assets.graph.folded.len();
    assert!(groups > 1);
    let _ = app.on_event(&Event::Key(KeyStroke {
        key: KeyCode::Char('f'),
        modifiers: Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        },
    }));
    for c in "apacinvoicesraw".chars() {
        let _ = app.on_event(&ch(c));
    }
    let text = screen(&mut app, 160, 44);
    assert!(text.contains("Find asset"), "{text}");
    let _ = app.on_event(&key(KeyCode::Enter));
    assert_eq!(
        app.selected_asset().map(AssetKey::to_slash).as_deref(),
        Some("bronze/apac/invoices_raw")
    );
    assert_eq!(app.assets.graph.folded.len(), groups - 1);
    let layout = app.assets.graph.layout.clone().unwrap();
    let pos = layout
        .position(graph_index(&app, "bronze/apac/invoices_raw"))
        .unwrap();
    assert!(
        !layout.folds.contains_key(&pos),
        "the asset is drawn on its own"
    );
    // shift+z again unfolds everything.
    let _ = app.on_event(&ch('Z'));
    assert!(app.assets.graph.folded.is_empty());
}

#[test]
fn running_assets_pulse_only_while_the_terminal_has_focus() {
    use bdag_client::models::AssetLatestInfo;
    use bmux_tui_runtime::Invalidation;
    let mut app = graph_app();
    let idle = |app: &mut App| {
        (0..4)
            .map(|_| app.on_tick().invalidation)
            .all(|i| i == Invalidation::None)
    };
    assert!(!app.graph_pulsing());
    let key = AssetKey::parse("silver/us/payments");
    let info: AssetLatestInfo = serde_json::from_value(json!({
        "assetKey": {"path": key.path}, "unstartedRunIds": [], "inProgressRunIds": ["r1"]
    }))
    .unwrap();
    let _ = app.on_message(Msg::Latest(vec![key], Ok(vec![info])));
    let index = graph_index(&app, "silver/us/payments");
    let _ = app.go_to_asset(index);
    let _ = screen(&mut app, 160, 44);
    assert!(app.graph_pulsing());
    assert!(!idle(&mut app), "the canvas redraws while something runs");
    app.terminal_focused = false;
    assert!(!app.graph_pulsing());
}

#[test]
fn run_steps_and_log_are_panes_and_errors_are_one_key_away() {
    let mut app = app_with_data("staging");
    let _ = app.on_event(&ch('2'));
    let _ = screen(&mut app, 160, 40);
    let _ = app.on_event(&key(KeyCode::Enter));
    let id = "aaaaaaaa-1111".to_owned();
    let detail: bdag_client::models::RunDetail = serde_json::from_value(json!({
        "runId": id, "status": "FAILURE", "jobName": "__ASSET_JOB",
        "creationTime": 1.0e9, "startTime": 1.0e9, "endTime": 1.0e9 + 30.0, "tags": [],
        "canTerminate": false, "runConfigYaml": "{}",
        "stepStats": [
            {"stepKey": "extract", "status": "SUCCESS", "startTime": 1.0e9, "endTime": 1.0e9 + 10.0, "attempts": [{}]},
            {"stepKey": "load", "status": "FAILURE", "startTime": 1.0e9 + 10.0, "endTime": 1.0e9 + 20.0, "attempts": [{}]}
        ]
    }))
    .unwrap();
    let _ = app.on_message(Msg::RunDetail(id.clone(), Ok(detail)));
    let mut events = Vec::new();
    for i in 0..40 {
        let failure = i == 12 || i == 30;
        events.push(json!({
            "__typename": if failure { "ExecutionStepFailureEvent" } else { "LogMessageEvent" },
            "message": if failure { format!("boom {i}") } else { format!("line {i}") },
            "timestamp": format!("{}", 1_000_000_000_000_u64 + i * 100),
            "level": if failure { "ERROR" } else { "INFO" },
            "stepKey": "load",
        }));
    }
    events.push(json!({
        "__typename": "MaterializationEvent", "message": "Materialized value",
        "timestamp": "1000000005000", "level": "DEBUG", "stepKey": "load",
        "assetKey": {"path": ["silver", "orders"]}, "partition": "2026-12-01",
        "metadataEntries": [{"__typename": "IntMetadataEntry", "label": "rows", "intValue": 42}]
    }));
    let events: Vec<RunEvent> = serde_json::from_value(json!(events)).unwrap();
    let _ = app.on_message(Msg::RunLogs(
        id,
        Ok(LogsPage {
            events,
            cursor: "c".to_owned(),
            has_more: false,
        }),
    ));
    let text = screen(&mut app, 160, 40);
    assert!(text.contains("▶ Run aaaaaaaa"), "{text}");
    assert!(text.contains("≡ Log"), "{text}");
    assert!(text.contains("extract") && text.contains("load"), "{text}");
    assert!(
        text.contains("all steps") && text.contains("20s"),
        "the time axis: {text}"
    );

    // A materialization shows a taste of its metadata, and enter all of it.
    let row = app.runs.page.as_ref().unwrap().filtered().len() - 1;
    app.runs.page.as_mut().unwrap().follow = false;
    app.runs.page.as_mut().unwrap().log_cursor = row;
    let text = screen(&mut app, 160, 40);
    assert!(text.contains("Materialized value · rows=42"), "{text}");
    let _ = app.on_event(&key(KeyCode::Enter));
    match app.modal.take() {
        Some(Modal::Text { lines, .. }) => {
            assert!(
                lines.iter().any(|l| l.contains("silver/orders")),
                "{lines:?}"
            );
            assert!(lines.iter().any(|l| l.trim() == "rows  42"), "{lines:?}");
        }
        other => panic!("expected the event detail, got {other:?}"),
    }

    // ] and [ walk the errors; following starts from the top.
    let _ = app.on_event(&ch('F'));
    assert!(app.runs.page.as_ref().unwrap().follow);
    let _ = app.on_event(&ch(']'));
    assert_eq!(app.runs.page.as_ref().unwrap().log_cursor, 12);
    let _ = app.on_event(&ch(']'));
    assert_eq!(app.runs.page.as_ref().unwrap().log_cursor, 30);
    let _ = app.on_event(&ch(']'));
    assert_eq!(
        app.runs.page.as_ref().unwrap().log_cursor,
        30,
        "no more below"
    );
    let _ = app.on_event(&ch('['));
    assert_eq!(app.runs.page.as_ref().unwrap().log_cursor, 12);

    // Tab focuses the steps pane; it closes like any pane, and the log
    // then names the run.
    let _ = app.on_event(&key(KeyCode::Tab));
    assert_eq!(app.focus, Focus::List);
    assert_eq!(app.run_pane(), crate::state::RunPane::Steps);
    let _ = app.dispatch_action(crate::keymap::Action::PaneClose);
    let text = screen(&mut app, 160, 40);
    assert!(!text.contains("▶ Run aaaaaaaa"), "{text}");
    assert!(text.contains("≡ Log  run aaaaaaaa"), "{text}");
    assert_eq!(app.focus, Focus::Detail);
}

/// Paint and adapt a frame as the terminal would get it.
fn frame_buffer(app: &mut App, w: u16, h: u16) -> bmux_tui::buffer::Buffer {
    use bmux_tui::frame::Frame;
    use bmux_tui::paint::PaintCx;
    let mut buffer = bmux_tui::buffer::Buffer::empty(bmux_tui::geometry::Rect::new(0, 0, w, h));
    {
        let mut frame = Frame::new(&mut buffer);
        let mut cx = PaintCx::new(&mut frame);
        crate::view::render(app, &mut cx);
    }
    if app.output.adapts(&app.theme) {
        app.output.adapt(&mut buffer, &app.theme);
    }
    buffer
}

#[test]
fn ascii_mode_draws_every_screen_in_plain_ascii() {
    let mut app = app_with_big_graph();
    app.output.ascii = true;
    let mut frames = Vec::new();
    frames.push(screen(&mut app, 160, 44));
    let _ = app.on_event(&ch('V'));
    frames.push(screen(&mut app, 160, 44));
    let _ = app.on_event(&ch('Z'));
    frames.push(screen(&mut app, 160, 44));
    let _ = app.on_event(&ch(':'));
    frames.push(screen(&mut app, 160, 44));
    let _ = app.on_event(&key(KeyCode::Escape));
    let mut data = app_with_data("staging");
    data.output.ascii = true;
    for tab in ['2', '3', '4', '5', '1', '?'] {
        let _ = data.on_event(&ch(tab));
        frames.push(screen(&mut data, 160, 40));
    }
    for frame in frames {
        if let Some(c) = frame.chars().find(|c| !c.is_ascii()) {
            panic!("{c:?} in an ASCII frame:\n{frame}");
        }
    }
}

#[test]
fn monochrome_reverses_highlights_and_native_colors_use_the_terminals() {
    use bmux_tui::geometry::Point;
    use bmux_tui::style::{Color, Modifier};
    let mut app = app_with_data("staging");
    app.output.depth = bmux_tui::capabilities::TerminalColorDepth::Monochrome;
    let buffer = frame_buffer(&mut app, 160, 40);
    let text = screen(&mut app, 160, 40);
    // The selected asset's row is reversed; plain rows are not.
    let row = text
        .lines()
        .position(|l| l.contains("▌· bronze/eu/orders/orders_raw"))
        .unwrap();
    let col = text.lines().nth(row).unwrap().find("bronze").unwrap();
    let at = |y: usize| {
        let x = text.lines().nth(y).unwrap()[..col].chars().count();
        buffer
            .get(Point::new(
                u16::try_from(x).unwrap(),
                u16::try_from(y).unwrap(),
            ))
            .unwrap()
            .style
    };
    assert!(
        at(row).modifiers.contains(Modifier::REVERSED),
        "the selection stands out"
    );
    let plain = text
        .lines()
        .position(|l| l.contains(" · gold/sales/revenue"))
        .unwrap();
    assert!(!at(plain).modifiers.contains(Modifier::REVERSED));

    // A theme whose canvas is the terminal's background writes it as such.
    let mut app = app_with_data("staging");
    let mut theme = bdag_theme::Theme::VAULT;
    theme.native.insert(theme.surface, Color::Default);
    theme.native.insert(theme.error, Color::Red);
    app.theme = theme;
    let buffer = frame_buffer(&mut app, 160, 40);
    let surface = Some(bdag_theme::color(bdag_theme::Theme::VAULT.surface));
    assert!(buffer.cells().iter().all(|c| c.style.bg != surface));
    assert!(
        buffer
            .cells()
            .iter()
            .any(|c| c.style.bg == Some(Color::Default))
    );
    assert!(
        buffer
            .cells()
            .iter()
            .all(|c| c.style.fg != Some(bdag_theme::color(bdag_theme::Theme::VAULT.error))),
        "error text uses the terminal's red"
    );
}

#[test]
fn sessions_come_back_where_they_were_left_and_the_tip_shows_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.toml");
    let with_state = || {
        let mut launch = launch("staging");
        launch.panes = Some(crate::panes::Panes::new(Some(path.clone())));
        let mut app = App::new(launch);
        app.client = None;
        app
    };
    let mut first = with_state();
    assert!(
        first.toasts.iter().any(|t| t.text.contains("Welcome")),
        "first run"
    );
    first.tab = Screen::Runs;
    first.runs.filter.set("failure");
    first.assets.filter.set("group:sales");
    first.assets.view = crate::state::AssetView::Graph;
    first
        .assets
        .graph
        .folded
        .insert(bdag_graph::Cluster::Location("ingest_eu".to_owned()));
    assert!(first.on_event(&ch('q')).is_none(), "q quits, saving first");

    let second = with_state();
    assert!(
        !second.toasts.iter().any(|t| t.text.contains("Welcome")),
        "once"
    );
    assert_eq!(second.tab, Screen::Runs);
    assert_eq!(second.runs.filter.value(), "failure");
    assert_eq!(second.assets.filter.value(), "group:sales");
    assert_eq!(second.assets.view, crate::state::AssetView::Graph);
    assert!(
        second
            .assets
            .graph
            .folded
            .contains(&bdag_graph::Cluster::Location("ingest_eu".to_owned()))
    );
}

#[test]
fn config_changes_apply_while_running() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut app = app_with_data("staging");
    assert_eq!(
        app.keymap
            .key(crate::keymap::Action::Materialize)
            .as_deref(),
        Some("m")
    );
    std::fs::write(
        &path,
        r#"
default_env = "staging"
[env.staging]
url = "https://dagster2.staging.example.com/graphql"
[keys.assets]
x = "materialize"
[ui]
glyphs = "ascii"
"#,
    )
    .unwrap();
    let loaded = bdag_config::load_from(Some(&path), None).unwrap();
    let _ = app.config_reloaded(Ok(loaded));
    assert_eq!(
        app.keymap
            .key(crate::keymap::Action::Materialize)
            .as_deref(),
        Some("x")
    );
    assert_eq!(app.env.url, "https://dagster2.staging.example.com/graphql");
    assert!(app.output.ascii);
    assert!(
        app.toasts.iter().any(|t| t.text == "Config reloaded"),
        "{:?}",
        app.toasts
    );

    // A broken file keeps what was loaded.
    let _ = app.config_reloaded(Err("expected `=`".to_owned()));
    assert!(app.toasts.iter().any(|t| t.text.contains("not reloaded")));
    assert_eq!(
        app.keymap
            .key(crate::keymap::Action::Materialize)
            .as_deref(),
        Some("x")
    );
}

#[test]
fn watched_runs_announce_when_they_finish() {
    let mut app = app_with_data("staging");
    // Launched here: seen active, then finished.
    app.watched.insert("cccccccc-3333".to_owned(), true);
    app.terminal_focused = false;
    let finished = run("cccccccc-3333", RunStatus::Success, "gold/sales/revenue");
    let update = app.on_message(Msg::Runs(Ok(vec![finished.clone()])));
    assert!(
        app.toasts
            .iter()
            .any(|t| t.text.starts_with("Run cccccccc success")),
        "{:?}",
        app.toasts
    );
    assert_eq!(
        update.commands.len(),
        1,
        "a desktop notification while unfocused"
    );
    assert!(!app.watched.contains_key("cccccccc-3333"));
    // Announced once.
    let before = app.toasts.len();
    let _ = app.on_message(Msg::Runs(Ok(vec![finished])));
    assert_eq!(app.toasts.len(), before);

    // Opened after it finished: nothing to announce.
    app.watched.insert("dddddddd-4444".to_owned(), false);
    let _ = app.on_message(Msg::Runs(Ok(vec![run(
        "dddddddd-4444",
        RunStatus::Failure,
        "gold/sales/revenue",
    )])));
    assert!(
        !app.toasts
            .iter()
            .any(|t| t.text.starts_with("Run dddddddd"))
    );
    assert!(app.watched.is_empty());
}

#[test]
fn help_opens_at_what_is_on_screen() {
    let mut app = graph_app();
    let _ = app.on_event(&ch('?'));
    let Some(Modal::Help { scroll }) = app.modal else {
        panic!("help");
    };
    assert!(scroll > 0);
    let lines = crate::view::modals::help_lines(&app.keymap);
    assert!(matches!(
        lines[scroll],
        crate::view::modals::HelpLine::Section(s) if s == crate::keymap::Scope::Graph.label()
    ));
}

/// Open the sample failed run with its steps and a short log.
pub fn open_sample_run(app: &mut App) {
    let _ = app.on_event(&key(KeyCode::Enter));
    let id = "aaaaaaaa-1111".to_owned();
    let detail: bdag_client::models::RunDetail = serde_json::from_value(json!({
        "runId": id, "status": "FAILURE", "jobName": "__ASSET_JOB",
        "creationTime": 1.0e9, "startTime": 1.0e9, "endTime": 1.0e9 + 30.0, "tags": [],
        "canTerminate": false, "runConfigYaml": "{}",
        "stepStats": [
            {"stepKey": "extract", "status": "SUCCESS", "startTime": 1.0e9, "endTime": 1.0e9 + 10.0, "attempts": [{}]},
            {"stepKey": "orders_daily", "status": "FAILURE", "startTime": 1.0e9 + 10.0, "endTime": 1.0e9 + 20.0, "attempts": [{}]}
        ]
    }))
    .unwrap();
    let _ = app.on_message(Msg::RunDetail(id.clone(), Ok(detail)));
    let events: Vec<RunEvent> = serde_json::from_value(json!([
        {"__typename": "RunStartEvent", "message": "Started.", "timestamp": "1000000000000", "level": "DEBUG"},
        {"__typename": "LogMessageEvent", "message": "Reading 1204 rows", "timestamp": "1000000005000", "level": "INFO", "stepKey": "extract"},
        {"__typename": "ExecutionStepFailureEvent", "message": "Execution of step failed.",
         "timestamp": "1000000020000", "level": "ERROR", "stepKey": "orders_daily",
         "error": {"message": "KeyError: 'customer_id'", "stack": ["  File x.py, line 3\n"], "errorChain": []}}
    ]))
    .unwrap();
    let _ = app.on_message(Msg::RunLogs(
        id,
        Ok(LogsPage {
            events,
            cursor: "c".to_owned(),
            has_more: false,
        }),
    ));
}

#[test]
fn sensor_cursors_and_partition_ranges_are_confirmed_writes() {
    use bdag_client::models::{
        InstigationStatus, InstigationType, PartitionState, PartitionStatus,
    };
    let mut app = app_with_data("staging");
    // A sensor with a cursor, and schedule ticks ahead.
    let mut sensor = app.automation.list.data.as_ref().unwrap()[0].clone();
    sensor.name = "orders_sensor".to_owned();
    sensor.kind = InstigationType::Sensor;
    sensor.status = InstigationStatus::Running;
    sensor.cursor = Some("41".to_owned());
    let mut schedule = app.automation.list.data.as_ref().unwrap()[0].clone();
    let now = bdag_client::models::format::now();
    schedule.upcoming = vec![now + 3600.0, now + 7200.0];
    let _ = app.on_message(Msg::Instigators(Ok(vec![sensor, schedule])));
    let _ = app.on_event(&ch('3'));
    let _ = app.on_event(&key(KeyCode::Down));
    let text = screen(&mut app, 160, 40);
    assert!(text.contains("next ticks"), "{text}");
    let _ = app.on_event(&key(KeyCode::Up));
    let _ = app.on_event(&ch('c'));
    for _ in 0..2 {
        let _ = app.on_event(&key(KeyCode::Backspace));
    }
    for c in "100".chars() {
        let _ = app.on_event(&ch(c));
    }
    let _ = app.on_event(&key(KeyCode::Enter));
    match &app.modal {
        Some(Modal::Confirm(c)) => {
            assert!(
                c.lines.iter().any(|l| l.contains("from: 41")),
                "{:?}",
                c.lines
            );
            assert!(
                c.lines.iter().any(|l| l.contains("to:   100")),
                "{:?}",
                c.lines
            );
        }
        other => panic!("expected a confirmation, got {other:?}"),
    }
    app.modal = None;

    // b on the Partitions tab opens the dialog on the cursor's partition,
    // typing.
    let _ = app.on_event(&ch('1'));
    let key_ = AssetKey::parse("bronze/eu/orders/orders_raw");
    let _ = app.go(Target::Asset {
        key: key_.to_slash(),
    });
    app.assets.tab = AssetTab::Partitions;
    app.focus = Focus::Detail;
    let parts: Vec<PartitionStatus> = ["2026-11-01", "2026-11-02", "2026-11-03"]
        .iter()
        .map(|k| PartitionStatus {
            key: (*k).to_owned(),
            state: PartitionState::Missing,
        })
        .collect();
    let _ = app.on_message(Msg::AssetPartitions(key_.clone(), Ok(parts)));
    app.assets.partition_cursor = 1;
    let _ = app.on_event(&ch('b'));
    load_launch(
        &mut app,
        vec![daily_space(&key_.to_slash(), &[PartitionState::Missing; 3])],
    );
    match &app.modal {
        Some(Modal::Launch(l)) => {
            assert_eq!(l.focus, crate::launch::Section::Choice);
            assert_eq!(l.positions(), [1], "the cursor's partition");
        }
        other => panic!("expected the launch dialog, got {other:?}"),
    }
    for c in "2026-11-02..2026-11-03".chars() {
        let _ = app.on_event(&ch(c));
    }
    let _ = app.on_event(&key(KeyCode::Enter));
    let _ = app.on_event(&key(KeyCode::Enter));
    match &app.modal {
        Some(Modal::Confirm(c)) => match &c.action {
            AppAction::Backfill { ranges, .. } => {
                assert_eq!(ranges[0].start, "2026-11-02");
                assert_eq!(ranges[0].end, "2026-11-03");
            }
            other => panic!("expected a backfill, got {other:?}"),
        },
        other => panic!("expected a confirmation, got {other:?}"),
    }
}

#[test]
fn the_run_queue_and_daemons_are_visible() {
    use bdag_client::models::{ConcurrencyPool, DaemonStatus, InstanceInfo, RunQueueConfig};
    let mut app = app_with_data("staging");
    let info = InstanceInfo {
        run_queuing_supported: true,
        run_queue_config: Some(RunQueueConfig {
            max_concurrent_runs: 10,
            tag_concurrency_limits_yaml: None,
        }),
        supports_concurrency_limits: true,
        concurrency_limits: vec![ConcurrencyPool {
            concurrency_key: "warehouse".to_owned(),
            slot_count: 4,
            limit: Some(4),
            active_slot_count: 3,
            pending_step_count: 2,
        }],
        daemons: vec![
            DaemonStatus {
                daemon_type: "SCHEDULER".to_owned(),
                required: true,
                healthy: Some(false),
                last_heartbeat_time: None,
                error: Some("lost connection".to_owned()),
            },
            DaemonStatus {
                daemon_type: "SENSOR".to_owned(),
                required: true,
                healthy: Some(true),
                last_heartbeat_time: None,
                error: None,
            },
        ],
        queued: 3,
        in_progress: 2,
        ..InstanceInfo::default()
    };
    let _ = app.on_message(Msg::Instance(Ok(info)));
    let _ = app.on_event(&ch('2'));
    let text = screen(&mut app, 160, 40);
    assert!(text.contains("2 running/10  3 queued"), "{text}");
    assert!(text.contains("⚠ 1 daemon down"), "{text}");
    // The warning is a button that opens the instance view.
    let warning = app
        .regions
        .borrow()
        .keys
        .iter()
        .find(|(a, _)| *a == crate::keymap::Action::Instance)
        .map(|(_, r)| *r)
        .expect("the daemon warning is clickable");
    let _ = app.on_event(&click_at(warning.x, warning.y));
    assert!(
        matches!(app.modal, Some(Modal::Text { .. })),
        "{:?}",
        app.modal
    );
    app.modal = None;
    let _ = app.on_event(&ch('I'));
    match &app.modal {
        Some(Modal::Text { lines, .. }) => {
            let all = lines.join("\n");
            assert!(
                all.contains("SCHEDULER") && all.contains("not running"),
                "{all}"
            );
            assert!(all.contains("lost connection"), "{all}");
            assert!(
                all.contains("warehouse") && all.contains("3/4 in use, 2 waiting"),
                "{all}"
            );
        }
        other => panic!("expected the instance overview, got {other:?}"),
    }
}

#[test]
fn automation_evaluations_explain_what_was_requested() {
    use bdag_client::models::ConditionEvaluation;
    let mut app = app_with_data("staging");
    let asset = AssetKey::parse("gold/sales/revenue");
    let _ = app.go(Target::Asset {
        key: asset.to_slash(),
    });
    let _ = screen(&mut app, 160, 40);
    let _ = app.on_event(&ch('a'));
    assert_eq!(app.assets.tab, AssetTab::Automation);
    let evaluations: Vec<ConditionEvaluation> = serde_json::from_value(json!([
        {"evaluationId": "12", "timestamp": 1.0e9, "numRequested": 1, "runIds": ["r-12"],
         "rootUniqueId": "a", "evaluationNodes": [
            {"uniqueId": "a", "userLabel": "eager", "expandedLabel": [], "numTrue": 1,
             "isPartitioned": false, "childUniqueIds": ["b", "c"]},
            {"uniqueId": "b", "userLabel": null, "expandedLabel": ["newly", "updated"], "numTrue": 1,
             "isPartitioned": false, "childUniqueIds": []},
            {"uniqueId": "c", "userLabel": "not in progress", "expandedLabel": [], "numTrue": 0,
             "isPartitioned": false, "childUniqueIds": []}
         ]},
        {"evaluationId": "11", "timestamp": 1.0e9, "numRequested": 0, "runIds": [],
         "rootUniqueId": "a", "evaluationNodes": []}
    ]))
    .unwrap();
    let _ = app.on_message(Msg::ConditionEvaluations(asset, Ok(evaluations)));
    let text = screen(&mut app, 160, 40);
    assert!(text.contains("requested 1 · 1 run"), "{text}");
    assert!(text.contains("nothing requested"), "{text}");
    assert!(text.contains("✓ eager"), "{text}");
    assert!(text.contains("  ✓ newly updated"), "{text}");
    assert!(text.contains("  ✗ not in progress"), "{text}");
    app.focus = Focus::Detail;
    let _ = app.on_event(&key(KeyCode::Enter));
    assert_eq!(
        app.runs.page.as_ref().map(|p| p.run_id.as_str()),
        Some("r-12")
    );
}

#[test]
fn a_run_compares_with_the_one_before() {
    let mut app = app_with_data("staging");
    let _ = app.on_event(&ch('2'));
    let _ = screen(&mut app, 160, 40);
    open_sample_run(&mut app);
    let previous: bdag_client::models::RunDetail = serde_json::from_value(json!({
        "runId": "99999999-0000", "status": "SUCCESS", "jobName": "__ASSET_JOB",
        "creationTime": 9.0e8, "startTime": 9.0e8, "endTime": 9.0e8 + 12.0, "tags": [],
        "canTerminate": false,
        "stepStats": [{"stepKey": "orders_daily", "status": "SUCCESS",
            "startTime": 9.0e8, "endTime": 9.0e8 + 4.0, "attempts": []}]
    }))
    .unwrap();
    let _ = app.on_message(Msg::PreviousRun(
        "aaaaaaaa-1111".to_owned(),
        Ok(Some(previous)),
    ));
    match &app.modal {
        Some(Modal::Text { title, lines, .. }) => {
            assert_eq!(title, "Run aaaaaaaa vs 99999999");
            let step = lines.iter().find(|l| l.contains("orders_daily")).unwrap();
            assert!(
                step.contains("✗ 10s") && step.contains("✓ 4s") && step.ends_with("+6s"),
                "{step}"
            );
        }
        other => panic!("expected the comparison, got {other:?}"),
    }
    app.modal = None;
    let _ = app.on_message(Msg::PreviousRun("aaaaaaaa-1111".to_owned(), Ok(None)));
    assert!(app.toasts.iter().any(|t| t.text.contains("No earlier")));
}

#[test]
fn jobs_launch_from_the_palette_with_a_preset_or_a_config_file() {
    use bdag_client::models::{JobInfo, JobPreset};
    let mut app = app_with_data("staging");
    let job = JobInfo {
        name: "nightly_export".to_owned(),
        description: Some("Exports the warehouse".to_owned()),
        address: RepoAddress {
            location: "analytics".to_owned(),
            repository: "__repository__".to_owned(),
        },
        is_asset_job: false,
        presets: vec![JobPreset {
            name: "full".to_owned(),
            run_config_yaml: "ops: {}".to_owned(),
        }],
    };
    let _ = app.on_message(Msg::Jobs(Ok(vec![job])));
    let launch = |app: &mut App, answer: &str| {
        let _ = app.on_event(&ch(':'));
        for c in "launch nightly".chars() {
            let _ = app.on_event(&ch(c));
        }
        let _ = app.on_event(&key(KeyCode::Enter));
        assert!(
            matches!(app.modal, Some(Modal::Prompt { .. })),
            "{:?}",
            app.modal
        );
        for c in answer.chars() {
            let _ = app.on_event(&ch(c));
        }
        let _ = app.on_event(&key(KeyCode::Enter));
        match app.modal.take() {
            Some(Modal::Confirm(c)) => c,
            other => panic!("expected a confirmation, got {other:?}"),
        }
    };
    let confirm = launch(&mut app, "full");
    assert!(
        confirm.lines.iter().any(|l| l == "config: preset full"),
        "{:?}",
        confirm.lines
    );

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("run.yaml");
    std::fs::write(
        &file,
        "ops:\n  export:\n    config:\n      day: 2026-12-01\n",
    )
    .unwrap();
    let confirm = launch(&mut app, &format!("@{}", file.display()));
    match &confirm.action {
        AppAction::LaunchJob {
            config: Some(c),
            preset: None,
            ..
        } => assert!(c.contains("day: 2026-12-01")),
        other => panic!("{other:?}"),
    }
    assert!(
        confirm.lines.iter().any(|l| l == "config: 4 lines"),
        "{:?}",
        confirm.lines
    );

    // The location shows its jobs.
    let _ = app.on_message(Msg::Locations(Ok(vec![
        bdag_client::models::LocationStatus {
            name: "analytics".to_owned(),
            loading: false,
            error: None,
            updated: 1.0e9,
            version_key: "v1".to_owned(),
            repositories: vec!["__repository__".to_owned()],
            libraries: Vec::new(),
        },
    ])));
    let _ = app.on_event(&ch('5'));
    let text = screen(&mut app, 160, 40);
    assert!(
        text.contains("▶ nightly_export  Exports the warehouse"),
        "{text}"
    );
}

#[test]
fn multi_partitions_show_as_a_matrix() {
    let mut app = app_with_data("staging");
    let asset = AssetKey::parse("bronze/eu/orders/orders_raw");
    let _ = app.go(Target::Asset {
        key: asset.to_slash(),
    });
    app.assets.tab = AssetTab::Partitions;
    app.focus = Focus::Detail;
    let mut parts = Vec::new();
    for day in ["2026-12-01", "2026-12-02", "2026-12-03"] {
        for region in ["eu", "us"] {
            parts.push(PartitionStatus {
                key: format!("{day}|{region}"),
                state: if region == "us" {
                    PartitionState::Failed
                } else {
                    PartitionState::Materialized
                },
            });
        }
    }
    let _ = app.on_message(Msg::AssetPartitions(asset, Ok(parts)));
    let text = screen(&mut app, 160, 40);
    assert!(
        text.contains("eu us"),
        "the regions head the columns: {text}"
    );
    assert!(text.contains("2026-12-02"), "{text}");
    assert_eq!(app.assets.partition_cols, 2);
    // Down moves to the same region on the next day.
    let _ = app.on_event(&key(KeyCode::Down));
    assert_eq!(app.assets.partition_cursor, 2);
}

fn right_click_at(x: u16, y: u16) -> Event {
    Event::Mouse(bmux_tui::event::MouseEvent::new(
        bmux_tui::event::MouseEventKind::Down(bmux_tui::event::MouseButton::Right),
        bmux_tui::geometry::Point::new(x, y),
    ))
}

fn context_labels(app: &App) -> Vec<String> {
    match &app.modal {
        Some(Modal::Context(menu)) => menu.items.iter().map(|i| i.label.clone()).collect(),
        _ => Vec::new(),
    }
}

fn list_rect(app: &App, kind: crate::state::ListKind) -> bmux_tui::geometry::Rect {
    app.regions
        .borrow()
        .lists
        .iter()
        .rev()
        .find(|l| l.kind == kind)
        .unwrap()
        .rect
}

#[test]
fn right_clicking_a_row_selects_it_and_offers_its_actions() {
    let mut app = app_with_data("staging");
    let _ = screen(&mut app, 160, 44);
    let list = list_rect(&app, crate::state::ListKind::Assets);
    let _ = app.on_event(&right_click_at(list.x + 2, list.y + 2));
    assert_eq!(app.assets.rows.selected, 2, "the row under the pointer");
    let labels = context_labels(&app);
    assert!(labels.contains(&"Open the detail".to_owned()), "{labels:?}");
    assert!(labels.contains(&"Materialize".to_owned()), "{labels:?}");
    // Drawn, with the bound keys beside the entries.
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("Open the detail"), "{frame}");
    let menu = list_rect(&app, crate::state::ListKind::Context);
    assert!(menu.x >= list.x + 2 && menu.y >= list.y + 2);
    // Hovering highlights, a click runs the entry.
    let open = labels.iter().position(|l| l == "Open the detail").unwrap();
    let y = menu.y + u16::try_from(open).unwrap();
    let _ = app.on_event(&Event::Mouse(bmux_tui::event::MouseEvent::new(
        bmux_tui::event::MouseEventKind::Move,
        bmux_tui::geometry::Point::new(menu.x + 2, y),
    )));
    match &app.modal {
        Some(Modal::Context(menu)) => assert_eq!(menu.rows.selected, open),
        other => panic!("{other:?}"),
    }
    let _ = app.on_event(&click_at(menu.x + 2, y));
    assert!(app.modal.is_none());
    assert_eq!(app.focus, Focus::Detail);
}

#[test]
fn context_menus_follow_the_screen_and_close_like_menus() {
    let mut app = app_with_data("staging");
    let _ = app.on_event(&ch('2'));
    let _ = screen(&mut app, 160, 44);
    let list = list_rect(&app, crate::state::ListKind::Runs);
    let _ = app.on_event(&right_click_at(list.x + 2, list.y));
    let labels = context_labels(&app);
    assert!(labels.contains(&"Open the run".to_owned()), "{labels:?}");
    assert!(
        labels.iter().any(|l| l.starts_with("Re-execute")),
        "{labels:?}"
    );
    let _ = app.on_event(&key(KeyCode::Escape));
    assert!(app.modal.is_none());
    // Opened at the bottom-right corner, it still fits on screen.
    let _ = app.on_event(&right_click_at(159, 43));
    let _ = screen(&mut app, 160, 44);
    if let Some(r) = app.regions.borrow().modal {
        assert!(r.right() <= 160 && r.bottom() <= 44, "{r:?}");
    }
    // A click outside closes it.
    let _ = app.on_event(&click_at(0, 20));
    assert!(app.modal.is_none());
}

#[test]
fn context_menu_key_and_arrows_reach_every_entry() {
    let mut app = app_with_data("staging");
    let _ = screen(&mut app, 160, 44);
    let _ = app.on_event(&Event::Key(bmux_keyboard::KeyStroke {
        key: KeyCode::F(10),
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    }));
    let labels = context_labels(&app);
    assert!(labels.contains(&"Open the detail".to_owned()), "{labels:?}");
    let _ = app.on_event(&key(KeyCode::Down));
    let _ = app.on_event(&key(KeyCode::Enter));
    assert!(app.modal.is_none() || !matches!(app.modal, Some(Modal::Context(_))));
}

#[test]
fn right_clicking_the_graph_offers_node_and_canvas_actions() {
    let mut app = app_with_big_graph();
    let _ = app.on_event(&ch('V'));
    let _ = app.go(Target::Asset {
        key: "silver/us/payments".to_owned(),
    });
    let _ = screen(&mut app, 160, 44);
    let (x, y) = app
        .graph_selection_point()
        .expect("selected node on screen");
    let _ = app.on_event(&right_click_at(x, y));
    let labels = context_labels(&app);
    assert!(labels.contains(&"Fold the group".to_owned()), "{labels:?}");
    assert!(labels.contains(&"Open the detail".to_owned()), "{labels:?}");
    let _ = app.on_event(&key(KeyCode::Escape));
    // Empty canvas: the view's own actions.
    let v = app.assets.graph.plane.viewport();
    let empty = (v.x..v.right())
        .flat_map(|x| (v.y..v.bottom()).map(move |y| (x, y)))
        .find(|&(x, y)| {
            app.assets.graph.node_at(x, y).is_none()
                && !app
                    .assets
                    .graph
                    .minimap()
                    .is_some_and(|r| x >= r.x && x < r.right() && y >= r.y && y < r.bottom())
        })
        .unwrap();
    let _ = app.on_event(&right_click_at(empty.0, empty.1));
    let labels = context_labels(&app);
    assert!(
        labels.contains(&"Fit the whole graph".to_owned()),
        "{labels:?}"
    );
}

#[test]
fn jobs_launch_from_a_click_or_the_locations_context_menu() {
    use bdag_client::models::JobInfo;
    let mut app = app_with_data("staging");
    let _ = app.on_message(Msg::Jobs(Ok(vec![JobInfo {
        name: "nightly_export".to_owned(),
        description: None,
        address: RepoAddress {
            location: "analytics".to_owned(),
            repository: "__repository__".to_owned(),
        },
        is_asset_job: false,
        presets: Vec::new(),
    }])));
    let _ = app.on_message(Msg::Locations(Ok(vec![
        bdag_client::models::LocationStatus {
            name: "analytics".to_owned(),
            loading: false,
            error: None,
            updated: 1.0e9,
            version_key: "v1".to_owned(),
            repositories: vec!["__repository__".to_owned()],
            libraries: Vec::new(),
        },
    ])));
    let _ = app.on_event(&ch('5'));
    let _ = screen(&mut app, 160, 44);
    let analytics = app
        .locations
        .data
        .iter()
        .flatten()
        .position(|l| l.name == "analytics")
        .unwrap();
    let list = list_rect(&app, crate::state::ListKind::Locations);
    let row = list.y + u16::try_from(analytics).unwrap();
    let _ = app.on_event(&right_click_at(list.x + 2, row));
    let labels = context_labels(&app);
    assert!(
        labels.contains(&"Launch nightly_export…".to_owned()),
        "{labels:?}"
    );
    let _ = app.on_event(&key(KeyCode::Escape));
    let _ = screen(&mut app, 160, 44);
    let (_, _, rect) = app.regions.borrow().jobs[0].clone();
    let _ = app.on_event(&click_at(rect.x + 1, rect.y));
    assert!(
        matches!(&app.modal, Some(Modal::Prompt { purpose: crate::state::PromptFor::LaunchJob { job, .. }, .. }) if job == "nightly_export"),
        "{:?}",
        app.modal
    );
}

#[test]
fn clicking_in_a_text_box_moves_its_cursor() {
    let mut app = app_with_data("staging");
    let _ = app.on_event(&ch(':'));
    for c in "abcd".chars() {
        let _ = app.on_event(&ch(c));
    }
    let _ = screen(&mut app, 160, 44);
    let field = app.regions.borrow().field.expect("the palette's query");
    // The cursor bar sits after "abcd"; click on "b".
    let _ = app.on_event(&click_at(field.x + 1, field.y));
    let _ = app.on_event(&ch('X'));
    match &app.modal {
        Some(Modal::Palette { query, .. }) => assert_eq!(query.value(), "aXbcd"),
        other => panic!("{other:?}"),
    }
    let frame = screen(&mut app, 160, 44);
    assert!(
        frame.contains("› aX▏bcd"),
        "the cursor is drawn where it is"
    );
    let _ = app.on_event(&key(KeyCode::Escape));
    // A kept filter starts editing where it is clicked.
    let _ = app.on_event(&ch('/'));
    for c in "gold".chars() {
        let _ = app.on_event(&ch(c));
    }
    let _ = app.on_event(&key(KeyCode::Enter));
    assert!(!app.editing());
    let _ = screen(&mut app, 160, 44);
    let field = app.regions.borrow().field.expect("the kept filter");
    let _ = app.on_event(&click_at(field.x, field.y));
    assert!(app.editing());
    assert_eq!(app.assets.filter.cursor(), 0);
}

#[test]
fn going_back_to_the_graph_keeps_the_camera_where_it_was() {
    let mut app = app_with_big_graph();
    let _ = app.on_event(&ch('V'));
    let _ = screen(&mut app, 160, 44);
    app.assets.graph.plane.settle();
    let _ = screen(&mut app, 160, 44);
    // Look somewhere else without changing the selection.
    for _ in 0..6 {
        let _ = app.on_event(&ch('L'));
    }
    app.assets.graph.plane.settle();
    let _ = screen(&mut app, 160, 44);
    let looked_at = app.assets.graph.plane.camera();
    let selected = app.assets.rows.selected;
    // To the list and back.
    let _ = app.on_event(&ch('V'));
    let _ = screen(&mut app, 160, 44);
    let _ = app.on_event(&ch('V'));
    let _ = screen(&mut app, 160, 44);
    app.assets.graph.plane.settle();
    assert_eq!(app.assets.rows.selected, selected);
    assert_eq!(
        app.assets.graph.plane.camera(),
        looked_at,
        "the camera stayed put"
    );
    // An asset picked in the list meanwhile is brought into view.
    let _ = app.on_event(&ch('V'));
    let _ = app.go(Target::Asset {
        key: "silver/us/payments".to_owned(),
    });
    let _ = app.on_event(&ch('V'));
    let _ = screen(&mut app, 160, 44);
    app.assets.graph.plane.settle();
    let _ = screen(&mut app, 160, 44);
    assert!(
        app.graph_selection_point().is_some(),
        "the new pick is on screen"
    );
}

/// An empty canvas cell (not a node, not the minimap).
fn empty_canvas_cell(app: &App) -> (u16, u16) {
    let v = app.assets.graph.plane.viewport();
    (v.x..v.right())
        .flat_map(|x| (v.y..v.bottom()).map(move |y| (x, y)))
        .find(|&(x, y)| {
            app.assets.graph.node_at(x, y).is_none()
                && !app
                    .assets
                    .graph
                    .minimap()
                    .is_some_and(|r| x >= r.x && x < r.right() && y >= r.y && y < r.bottom())
        })
        .unwrap()
}

#[test]
fn clicking_empty_canvas_selects_nothing() {
    use bmux_tui::event::{MouseButton, MouseEventKind};
    let mut app = app_with_big_graph();
    let _ = app.on_event(&ch('V'));
    let _ = app.go(Target::Asset {
        key: "silver/us/payments".to_owned(),
    });
    let _ = screen(&mut app, 160, 44);
    let marked = app.cursor_index().unwrap();
    app.assets.marked.insert(marked);
    let (x, y) = empty_canvas_cell(&app);
    let _ = app.on_event(&mouse_with(
        MouseEventKind::Down(MouseButton::Left),
        x,
        y,
        false,
        false,
    ));
    let _ = app.on_event(&mouse_with(
        MouseEventKind::Up(MouseButton::Left),
        x,
        y,
        false,
        false,
    ));
    assert!(app.selected_asset().is_none(), "nothing selected");
    assert!(
        app.assets.marked.is_empty(),
        "the multi-selection is cleared too"
    );
    assert!(!crate::keymap::Action::Materialize.available(&app));
    let frame = screen(&mut app, 160, 44);
    assert!(
        !frame.contains("silver/us/payments"),
        "no expanded selection"
    );
    // A key or a click selects again.
    let _ = app.on_event(&key(KeyCode::Down));
    assert!(app.selected_asset().is_some());
}

#[test]
fn the_graph_camera_comes_back_after_a_relaunch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.toml");
    let mut first = app_with_big_graph();
    first.panes.state_file = Some(path.clone());
    let _ = first.on_event(&ch('V'));
    let _ = screen(&mut first, 160, 44);
    for _ in 0..5 {
        let _ = first.on_event(&ch('L'));
    }
    let _ = first.on_event(&ch('+'));
    first.assets.graph.plane.settle();
    let _ = screen(&mut first, 160, 44);
    let looked_at = first.assets.graph.plane.camera();
    // Quit with the key, as people do.
    assert!(first.on_event(&ch('q')).is_none());

    let mut second = app_with_big_graph();
    second.panes.state_file = Some(path.clone());
    let file = crate::session::read(&path);
    second.restore_session(&file.sessions[&second.env_name]);
    if let Some(target) = second.pending_open.take() {
        let _ = second.go(target);
    }
    let _ = second.sync_graph();
    let _ = screen(&mut second, 160, 44);
    second.assets.graph.plane.settle();
    let _ = screen(&mut second, 160, 44);
    assert_eq!(second.assets.graph.plane.camera(), looked_at);
}

#[test]
fn the_session_is_saved_in_the_background_once_the_graph_is_in() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.toml");
    let mut app = app_with_big_graph();
    app.panes.state_file = Some(path.clone());
    let _ = app.on_event(&ch('V'));
    let _ = screen(&mut app, 160, 44);
    for _ in 0..(5 * crate::update::TICKS_PER_SEC) {
        let _ = app.on_tick();
    }
    let saved = crate::session::read(&path);
    let session = &saved.sessions[&app.env_name];
    assert!(session.graph && session.camera.is_some(), "{session:?}");
    // Unchanged: not written again.
    std::fs::remove_file(&path).unwrap();
    for _ in 0..(5 * crate::update::TICKS_PER_SEC) {
        let _ = app.on_tick();
    }
    assert!(!path.exists());
}

#[test]
fn hovering_shows_the_whole_name_at_any_zoom() {
    let mut app = app_with_big_graph();
    let _ = app.go(Target::Asset {
        key: "gold/revenue".to_owned(),
    });
    let _ = app.on_event(&ch('V'));
    let _ = screen(&mut app, 160, 44);
    // Far enough out that nodes are dots with labels beside them.
    let node_h = app
        .assets
        .graph
        .layout
        .as_ref()
        .unwrap()
        .options
        .node_height;
    {
        let mut t = app.assets.graph.plane.target();
        t.zoom = 0.5 / node_h;
        app.assets.graph.plane.set_target(t);
    }
    app.assets.graph.plane.settle();
    let key = "bronze/apac/shipments_raw";
    let hover = |app: &mut App, (x, y): (u16, u16)| {
        let _ = app.on_event(&Event::Mouse(bmux_tui::event::MouseEvent::new(
            bmux_tui::event::MouseEventKind::Move,
            bmux_tui::geometry::Point::new(x, y),
        )));
        screen(app, 160, 44)
    };
    let cell = node_cell(&mut app, key);
    let frame = hover(&mut app, cell);
    let hovered = app.assets.graph.hover().expect("hovering a dot");
    let layout = app.assets.graph.layout.clone().unwrap();
    let hovered_key = app.graph().unwrap().nodes()[layout.nodes[hovered].index]
        .asset_key
        .to_slash();
    assert!(
        frame.contains(&hovered_key),
        "the whole name of {hovered_key} shows (wanted {key})\n{frame}"
    );
    // At the canvas's right edge, the name goes left of the node instead.
    let v = app.assets.graph.plane.viewport();
    let zoom = app.assets.graph.plane.camera().zoom;
    {
        let mut t = app.assets.graph.plane.target();
        t.x -= f64::from(v.width / 2 - 3) / zoom;
        app.assets.graph.plane.set_target(t);
    }
    app.assets.graph.plane.settle();
    app.assets.graph.input.clear_hover();
    let _ = screen(&mut app, 160, 44);
    let (wx, wy) = layout.center(hovered);
    let (sx, sy) = app.assets.graph.plane.to_screen(wx, wy);
    assert!(sx > f64::from(v.right()) - 6.0, "near the right edge: {sx}");
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let frame = hover(&mut app, (sx as u16, sy as u16));
    let now = app
        .assets
        .graph
        .hover()
        .expect("hovering the dot at the edge");
    let now_key = app.graph().unwrap().nodes()[layout.nodes[now].index]
        .asset_key
        .to_slash();
    assert!(
        frame.contains(&now_key),
        "{now_key} shown at the edge\n{frame}"
    );
}

pub fn sample_models() -> Vec<bdag_assistant_models::ModelChoice> {
    let model =
        |provider: &str, id: &str, label: &str, efforts: &[&str], prices: Option<(f64, f64)>| {
            bdag_assistant_models::ModelChoice {
                provider: provider.to_owned(),
                model: id.to_owned(),
                label: label.to_owned(),
                efforts: efforts.iter().map(|e| (*e).to_owned()).collect(),
                input_usd_per_million: prices.map(|p| p.0),
                output_usd_per_million: prices.map(|p| p.1),
            }
        };
    vec![
        model("anthropic", "fast-1", "Fast One", &[], Some((1.0, 5.0))),
        model(
            "anthropic",
            "deep-2",
            "Deep Two",
            &["low", "medium", "high"],
            Some((3.0, 15.0)),
        ),
        model("openai", "other-3", "Other Three", &["low", "high"], None),
    ]
}

#[test]
fn the_model_picker_filters_chooses_and_remembers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.toml");
    let mut app = app_with_data("staging");
    app.panes.state_file = Some(path.clone());
    app.assistant.models = sample_models();
    let _ = app.dispatch_action(crate::keymap::Action::AssistantModel);
    let labels = |app: &App| match &app.modal {
        Some(Modal::Palette { items, .. }) => {
            items.iter().map(|i| i.label.clone()).collect::<Vec<_>>()
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(labels(&app).len(), 4, "the default and three models");
    assert!(labels(&app)[0].contains("Bcode's default"));
    for c in "deep".chars() {
        let _ = app.on_event(&ch(c));
    }
    assert!(labels(&app)[0].contains("Deep Two"), "{:?}", labels(&app));
    let frame = screen(&mut app, 160, 44);
    assert!(
        frame.contains("effort low/medium/high · $3/$15 per M"),
        "{frame}"
    );
    // Tab steps the highlighted model's effort without closing.
    let _ = app.on_event(&key(KeyCode::Tab));
    assert_eq!(app.assistant.effort.as_deref(), Some("low"));
    assert!(matches!(app.modal, Some(Modal::Palette { .. })));
    app.assistant.effort = None;
    let _ = app.on_event(&key(KeyCode::Enter));
    assert_eq!(app.assistant.model_choice().unwrap().model, "deep-2");
    // Reasoning effort cycles through what the model accepts.
    let _ = app.dispatch_action(crate::keymap::Action::AssistantEffort);
    assert_eq!(app.assistant.effort.as_deref(), Some("low"));
    let _ = app.dispatch_action(crate::keymap::Action::AssistantEffort);
    assert_eq!(app.assistant.effort.as_deref(), Some("medium"));
    // Remembered: a new run picks them again once models arrive.
    let saved = crate::session::read(&path).assistant;
    assert_eq!(saved.model.as_deref(), Some("anthropic/deep-2"));
    let mut again = app_with_data("staging");
    again.assistant.remembered = saved;
    let _ = again.on_assistant_event(bdag_assistant_models::AssistantEvent::Ready {
        runtime: "test".to_owned(),
        models: sample_models(),
    });
    assert_eq!(again.assistant.model_choice().unwrap().model, "deep-2");
    assert_eq!(again.assistant.effort.as_deref(), Some("medium"));
    // A model without that effort drops it.
    let _ = again.choose_model(Some(2));
    assert_eq!(again.assistant.effort, None);
}

#[test]
fn the_conversation_picker_opens_and_deletes_with_a_second_press() {
    let mut app = app_with_data("staging");
    let conversation = |id: &str, title: &str| bdag_assistant_models::ConversationSummary {
        session_id: id.to_owned(),
        title: title.to_owned(),
        updated: bdag_client::models::format::now() - 120.0,
    };
    app.assistant.conversations = vec![
        conversation("s-1", "Why did nightly fail?"),
        conversation("s-2", "Backfill plan"),
    ];
    let _ = app.open_conversation_picker();
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("New conversation"), "{frame}");
    assert!(
        frame.contains("Why did nightly fail?") && frame.contains("2m ago"),
        "{frame}"
    );
    // Down to the first saved one; the first delete asks, the second deletes.
    let _ = app.on_event(&key(KeyCode::Down));
    let alt_d = Event::Key(KeyStroke {
        key: KeyCode::Char('d'),
        modifiers: Modifiers {
            alt: true,
            ..Modifiers::NONE
        },
    });
    let _ = app.on_event(&alt_d);
    assert_eq!(app.assistant.conversations.len(), 2);
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("again deletes"), "{frame}");
    let _ = app.on_event(&alt_d);
    assert_eq!(app.assistant.conversations.len(), 1);
    assert_eq!(app.assistant.conversations[0].session_id, "s-2");
    // Filtering by title.
    for c in "backfill".chars() {
        let _ = app.on_event(&ch(c));
    }
    match &app.modal {
        Some(Modal::Palette { items, .. }) => {
            assert!(items.iter().any(|i| i.label.contains("Backfill plan")));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn reasoning_folds_and_replies_render_as_markdown() {
    use bdag_assistant_models::{Transcript, TranscriptItem};
    let mut app = app_with_data("staging");
    app.assistant.status = crate::assistant::Status::Ready("test".to_owned());
    app.assistant.open = true;
    app.focus = Focus::Assistant;
    app.assistant.transcript = Some(Transcript {
        session_id: "s-1".to_owned(),
        title: None,
        items: vec![
            TranscriptItem::User {
                text: "why?".to_owned(),
            },
            TranscriptItem::Reasoning {
                text: "the sensor skipped because the cursor was stale".to_owned(),
            },
            TranscriptItem::Assistant {
                text: "## Cause\n\n| step | status |\n|---|---|\n| load | failed |\n".to_owned(),
                streaming: false,
            },
        ],
        turn_active: false,
        thinking: None,
        model: None,
        pending_permissions: Vec::new(),
        cost: None,
        error: None,
    });
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("▸ thinking · 8 words"), "{frame}");
    assert!(!frame.contains("cursor was stale"), "folded");
    // A click unfolds it.
    let (_, rect) = app.regions.borrow().reasoning[0];
    let _ = app.on_event(&click_at(rect.x + 2, rect.y));
    let frame = screen(&mut app, 160, 44);
    assert!(
        frame.contains("▾ thinking") && frame.contains("cursor was stale"),
        "{frame}"
    );
    // The key folds and unfolds them all.
    let alt_t = Event::Key(KeyStroke {
        key: KeyCode::Char('t'),
        modifiers: Modifiers {
            alt: true,
            ..Modifiers::NONE
        },
    });
    let _ = app.on_event(&alt_t);
    assert!(app.assistant.show_reasoning);
    if cfg!(feature = "assistant") {
        assert!(!frame.contains("|---|"), "a table, not its source\n{frame}");
        assert!(!frame.contains("## Cause"), "{frame}");
    }
}

/// The launch dialog's data, from a real env:
/// `BDAG_PREVIEW_ENV=<env> cargo test -p bdag_app live_partition_spaces -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs network access to a Dagster env"]
async fn live_partition_spaces() {
    let env = std::env::var("BDAG_PREVIEW_ENV").ok();
    let app = App::new(live_launch(env.as_deref()));
    let client = app.client.clone().expect("client");
    let nodes = client.asset_graph().await.expect("graph");
    let keys: Vec<AssetKey> = nodes
        .iter()
        .filter(|n| n.is_partitioned)
        .take(40)
        .map(|n| n.asset_key.clone())
        .collect();
    let spaces = client.partition_spaces(&keys).await.expect("spaces");
    assert_eq!(
        spaces.len(),
        keys.len(),
        "every partitioned asset has a space"
    );
    let mut seen = std::collections::BTreeSet::new();
    for space in &spaces {
        if !seen.insert(space.scheme()) {
            continue;
        }
        let all: Vec<usize> = (0..space.partitions.len()).collect();
        let counts = space.counts(&all);
        println!(
            "{} {:?} {:?} dims={:?} keys={} failed={} missing={} policy={:?}",
            space.asset,
            space.kind,
            space.description,
            space
                .dimensions
                .iter()
                .map(|d| (d.name.clone(), d.kind, d.keys.len(), d.dynamic_set.clone()))
                .collect::<Vec<_>>(),
            space.partitions.len(),
            counts.failed,
            counts.missing,
            space.policy
        );
        assert_eq!(
            space.partitions.len(),
            space
                .dimensions
                .iter()
                .map(|d| d.keys.len())
                .product::<usize>()
        );
    }
}

#[test]
fn two_dimensions_dynamic_keys_and_the_preview() {
    use bdag_client::models::partition_pick::{Dimension, PartitionKind, PartitionSpace};
    let mut app = app_with_big_graph();
    let asset = "silver/eu/orders";
    let _ = app.go(Target::Asset {
        key: asset.to_owned(),
    });
    let _ = app.on_event(&ch('m'));
    let dates = ["2026-11-01", "2026-11-02", "2026-11-03"];
    let regions = ["eu", "us"];
    let space = PartitionSpace {
        asset: AssetKey::parse(asset),
        kind: PartitionKind::Multi,
        description: "Multi-partitioned".to_owned(),
        dimensions: vec![
            Dimension {
                name: "date".to_owned(),
                kind: PartitionKind::TimeWindow,
                dynamic_set: None,
                keys: dates.iter().map(|d| (*d).to_owned()).collect(),
            },
            Dimension {
                name: "region".to_owned(),
                kind: PartitionKind::Dynamic,
                dynamic_set: Some("regions".to_owned()),
                keys: regions.iter().map(|r| (*r).to_owned()).collect(),
            },
        ],
        partitions: dates
            .iter()
            .flat_map(|d| regions.iter().map(move |r| format!("{d}|{r}")))
            .map(|key| PartitionStatus {
                key,
                state: PartitionState::Missing,
            })
            .collect(),
        policy: None,
    };
    load_launch(&mut app, vec![space]);
    let frame = screen(&mut app, 160, 44);
    assert!(
        frame.contains("date · 3") && frame.contains("region · 2"),
        "{frame}"
    );
    // The latest date with every region: two partitions, sent as keys.
    let positions = match &app.modal {
        Some(Modal::Launch(l)) => l.positions(),
        other => panic!("{other:?}"),
    };
    assert_eq!(positions, [4, 5]);
    // Only "us": over to the region list, unchoose "eu".
    let _ = app.on_event(&key(KeyCode::Right));
    let _ = app.on_event(&ch(' '));
    let _ = app.on_event(&key(KeyCode::Enter));
    match &app.modal {
        Some(Modal::Confirm(c)) => match &c.action {
            AppAction::Materialize { partition, .. } => {
                assert_eq!(partition.as_deref(), Some("2026-11-03|us"));
            }
            other => panic!("one partition is a run, got {other:?}"),
        },
        other => panic!("{other:?}"),
    }
    let _ = app.on_event(&key(KeyCode::Escape));
    // The preview lists what each asset gets.
    let _ = app.on_event(&ch('p'));
    let frame = screen(&mut app, 160, 44);
    assert!(
        frame.contains("partitions") && frame.contains(asset),
        "{frame}"
    );
    let _ = app.on_event(&ch('p'));
    // A new dynamic key goes through its own confirmation, then back.
    let _ = app.on_event(&key(KeyCode::Right));
    let _ = app.on_event(&ch('+'));
    for c in "apac".chars() {
        let _ = app.on_event(&ch(c));
    }
    let _ = app.on_event(&key(KeyCode::Enter));
    match &app.modal {
        Some(Modal::Confirm(c)) => match &c.action {
            AppAction::AddDynamicPartition { set, key, .. } => {
                assert_eq!((set.as_str(), key.as_str()), ("regions", "apac"));
            }
            other => panic!("expected adding a key, got {other:?}"),
        },
        other => panic!("{other:?}"),
    }
    let _ = app.on_event(&key(KeyCode::Escape));
    assert!(matches!(app.modal, Some(Modal::Launch(_))));
}

#[test]
fn assistant_launches_open_the_dialog_prefilled_and_report_back() {
    use PartitionState::{Failed as F, Materialized as M};
    let mut app = app_with_data("staging");
    let asset = "silver/eu/orders/orders_daily";
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let _ = app.answer_host(bdag_assistant_models::HostRequest {
        query: bdag_assistant_models::HostQuery::Launch(bdag_assistant_models::LaunchRequest {
            assets: vec![asset.to_owned()],
            preset: Some("failed".to_owned()),
            tags: [("why".to_owned(), "retry".to_owned())].into(),
            force_backfill: true,
            ..bdag_assistant_models::LaunchRequest::default()
        }),
        reply: tx,
    });
    load_launch(&mut app, vec![daily_space(asset, &[M, F, M, F])]);
    match &app.modal {
        Some(Modal::Launch(l)) => {
            assert_eq!(l.positions(), [1, 3], "the failed ones");
            assert_eq!(l.tags.value(), "why=retry");
            assert!(l.force_backfill);
        }
        other => panic!("expected the launch dialog, got {other:?}"),
    }
    assert!(rx.try_recv().is_err(), "still waiting for the user");
    let _ = app.on_event(&key(KeyCode::Escape));
    assert!(app.modal.is_none());
    let answer = rx.try_recv().expect("an answer");
    assert!(answer.unwrap_err().contains("closed"));

    // Ranges select their keys; launching hands the reply to the confirmation.
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let _ = app.answer_host(bdag_assistant_models::HostRequest {
        query: bdag_assistant_models::HostQuery::Launch(bdag_assistant_models::LaunchRequest {
            assets: vec![asset.to_owned()],
            ranges: vec![bdag_assistant_models::KeyRange {
                start: "2026-11-02".to_owned(),
                end: "2026-11-03".to_owned(),
            }],
            ..bdag_assistant_models::LaunchRequest::default()
        }),
        reply: tx,
    });
    load_launch(&mut app, vec![daily_space(asset, &[M, F, M, F])]);
    match &app.modal {
        Some(Modal::Launch(l)) => assert_eq!(l.positions(), [1, 2]),
        other => panic!("{other:?}"),
    }
    let _ = app.on_event(&key(KeyCode::Enter));
    let _ = app.on_event(&key(KeyCode::Escape));
    let answer = rx.try_recv().expect("declined");
    assert!(answer.unwrap_err().contains("declined"));
}

#[test]
fn edges_meet_their_arrowheads_at_any_camera_offset() {
    // The arrowhead: three dots tall on the left, its tip on dot row 1.
    const ARROW: char = '⠗';
    // Dots of each row of a braille cell, both columns.
    const ROWS: [u32; 4] = [0x01 | 0x08, 0x02 | 0x10, 0x04 | 0x20, 0x40 | 0x80];
    let mut app = app_with_big_graph();
    let _ = app.go(Target::Asset {
        key: "gold/revenue".to_owned(),
    });
    let _ = app.on_event(&ch('V'));
    let _ = screen(&mut app, 160, 44);
    // Close enough for pills and arrowheads.
    let node_h = app
        .assets
        .graph
        .layout
        .as_ref()
        .unwrap()
        .options
        .node_height;
    let zoom = 1.0 / node_h;
    let (mut arrows, mut straight) = (0, 0);
    for step in 0..8 {
        {
            let mut t = app.assets.graph.plane.target();
            t.zoom = zoom;
            app.assets.graph.plane.set_target(t);
        }
        {
            let mut t = app.assets.graph.plane.target();
            t.y += 0.37 / zoom;
            app.assets.graph.plane.set_target(t);
        }
        app.assets.graph.plane.settle();
        let frame = screen(&mut app, 160, 44);
        assert!(!frame.contains('▸'), "arrowheads are dots now\n{frame}");
        for line in frame.lines() {
            let chars: Vec<char> = line.chars().collect();
            for (i, c) in chars.iter().enumerate() {
                if *c != ARROW || i < 2 {
                    continue;
                }
                arrows += 1;
                // A straight run into the arrow (two cells on one dot row;
                // converging curves still bend there) lies on the tip's row.
                let row_of = |c: char| {
                    let bits = (c as u32).wrapping_sub(0x2800);
                    ROWS.iter()
                        .position(|r| bits != 0 && bits <= 0xff && bits & !r == 0)
                };
                let (near, far) = (row_of(chars[i - 1]), row_of(chars[i - 2]));
                if let Some(row) = near.filter(|_| near == far) {
                    straight += 1;
                    assert_eq!(
                        row, 1,
                        "step {step}: a straight edge on dot row {row} meets ▸ on row 1\n{frame}"
                    );
                }
            }
        }
    }
    assert!(
        arrows > 10 && straight > 5,
        "{arrows} arrowheads, {straight} straight runs checked"
    );
}

/// The assistant's GraphQL path against a real env:
/// `BDAG_PREVIEW_ENV=<env> cargo test -p bdag_app live_graphql -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs network access to a Dagster env"]
async fn live_graphql() {
    let env = std::env::var("BDAG_PREVIEW_ENV").ok();
    let app = App::new(live_launch(env.as_deref()));
    let client = app.client.clone().expect("client");
    let query = "query Latest($keys: [AssetKeyInput!]!) { assetsLatestInfo(assetKeys: $keys) \
                 { assetKey { path } latestMaterialization { timestamp } } }";
    bdag_client::graphql::check_read_only(query, true).expect("valid");
    let nodes = client.asset_graph().await.expect("graph");
    let keys: Vec<serde_json::Value> = nodes
        .iter()
        .filter(|n| !n.is_partitioned)
        .take(5)
        .map(|n| json!({ "path": n.asset_key.path }))
        .collect();
    let data = client
        .raw(query, json!({ "keys": keys }))
        .await
        .expect("query");
    println!("{data:#}");
    assert!(
        data["assetsLatestInfo"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );
}

/// The assistant's bulk queries against a real env:
/// `BDAG_PREVIEW_ENV=<env> cargo test -p bdag_app live_bulk_queries -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs network access to a Dagster env"]
async fn live_bulk_queries() {
    let env = std::env::var("BDAG_PREVIEW_ENV").ok();
    let app = App::new(live_launch(env.as_deref()));
    let client = app.client.clone().expect("client");
    let now = bdag_client::models::format::now();
    let week_ago = now - 604_800.0;
    let since = now - 72_000.0;
    #[allow(clippy::cast_possible_truncation)]
    let filter = bdag_client::RunsFilter {
        created_after: Some(since as i64),
        ..bdag_client::RunsFilter::default()
    };
    let runs = client.runs(&filter, None, 500).await.expect("runs");
    println!("runs created in the last 20h: {}", runs.len());
    assert!(runs.iter().all(|r| r.creation_time >= since - 60.0));
    let nodes = client.asset_graph().await.expect("graph");
    let sample: Vec<AssetKey> = nodes
        .iter()
        .filter(|n| !n.is_partitioned)
        .take(20)
        .map(|n| n.asset_key.clone())
        .collect();
    let events = client
        .asset_events(
            &sample,
            Some(week_ago),
            None,
            5,
            &["MATERIALIZATION", "FAILED_TO_MATERIALIZE"],
        )
        .await
        .expect("events");
    println!("events in 7 days: {}", events.len());
    if let Some(e) = events.first() {
        println!(
            "e.g. {} {} {:?} {:?}",
            e.asset,
            e.kind,
            e.run_id,
            e.metadata.iter().take(3).collect::<Vec<_>>()
        );
    }
    let partitioned: Vec<AssetKey> = nodes
        .iter()
        .filter(|n| n.is_partitioned)
        .take(10)
        .map(|n| n.asset_key.clone())
        .collect();
    let stats = client.partition_stats(&partitioned).await.expect("stats");
    println!(
        "partition stats for {} assets, e.g. {:?}",
        stats.len(),
        stats.first()
    );
    assert!(!stats.is_empty(), "partition stats");
}

#[test]
fn launches_span_code_locations_and_partition_schemes_under_one_confirmation() {
    use PartitionState::{Failed as F, Materialized as M, Missing as X};
    // Unpartitioned assets in two code locations: one run each.
    let mut app = app_with_data("staging");
    for key in ["gold/sales/revenue", "silver/eu/billing/invoices"] {
        app.assets.marked.insert(graph_index(&app, key));
    }
    let _ = app.on_event(&ch('m'));
    match &app.modal {
        Some(Modal::Confirm(c)) => {
            assert!(
                c.lines
                    .iter()
                    .any(|l| l.contains("2 runs (one per code location and job)")),
                "{:?}",
                c.lines
            );
        }
        other => panic!("expected a confirmation, got {other:?}"),
    }

    // Two partition schemes among the most upstream assets: a preset makes
    // one backfill per scheme, in one confirmation.
    let mut app = app_with_big_graph();
    for key in ["silver/eu/orders", "silver/us/orders"] {
        app.assets.marked.insert(graph_index(&app, key));
    }
    let _ = app.on_event(&ch('m'));
    let mut weekly = daily_space("silver/us/orders", &[F, M, M]);
    weekly.description = "Weekly".to_owned();
    load_launch(
        &mut app,
        vec![daily_space("silver/eu/orders", &[M, F, X, M]), weekly],
    );
    // Custom keys can't span schemes.
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("partitioned 2 ways"), "{frame}");
    let _ = app.on_event(&ch('f'));
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("→ backfill · 2 partitions"), "{frame}");
    let _ = app.on_event(&key(KeyCode::Enter));
    match &app.modal {
        Some(Modal::Confirm(c)) => match &c.action {
            AppAction::Batch { actions, .. } => {
                assert_eq!(actions.len(), 2);
                let keys: Vec<Vec<String>> = actions
                    .iter()
                    .map(|a| match a {
                        AppAction::Backfill { partitions, .. } => partitions.clone(),
                        other => panic!("{other:?}"),
                    })
                    .collect();
                assert_eq!(
                    keys,
                    [vec!["2026-11-02".to_owned()], vec!["2026-11-01".to_owned()]]
                );
                assert!(
                    c.lines.iter().any(|l| l.starts_with("1. Backfill")),
                    "{:?}",
                    c.lines
                );
                assert!(
                    c.lines.iter().any(|l| l.starts_with("2. Backfill")),
                    "{:?}",
                    c.lines
                );
            }
            other => panic!("expected a batch, got {other:?}"),
        },
        other => panic!("expected a confirmation, got {other:?}"),
    }
}

#[test]
fn deploys_and_refresh_reload_the_asset_graph() {
    let location = |version: &str| bdag_client::models::LocationStatus {
        name: "analytics".to_owned(),
        loading: false,
        error: None,
        updated: 1.0e9,
        version_key: version.to_owned(),
        repositories: vec!["__repository__".to_owned()],
        libraries: Vec::new(),
    };
    let mut app = app_with_data("staging");
    let _ = app.on_message(Msg::Locations(Ok(vec![location("v1")])));
    assert!(!app.graph.loading, "the first poll is not a deploy");
    let _ = app.on_message(Msg::Locations(Ok(vec![location("v1")])));
    assert!(!app.graph.loading, "nothing changed");
    let _ = app.on_message(Msg::Locations(Ok(vec![location("v2")])));
    assert!(app.graph.loading, "a new code version reloads the assets");
    assert!(
        app.toasts
            .iter()
            .any(|t| t.text.contains("analytics changed")),
        "{:?}",
        app.toasts
    );
    // `r` on the Assets screen reloads the graph too.
    let mut app = app_with_data("staging");
    assert!(!app.graph.loading);
    let _ = app.on_event(&ch('r'));
    assert!(app.graph.loading);
}

#[test]
fn the_assistant_sees_the_selection_and_what_was_done() {
    let mut app = app_with_data("staging");
    for key in ["gold/sales/revenue", "silver/eu/billing/invoices"] {
        app.assets.marked.insert(graph_index(&app, key));
    }
    let _ = app.on_event(&ch('m'));
    assert!(matches!(app.modal, Some(Modal::Confirm(_))));
    let _ = app.on_event(&key(KeyCode::Escape));
    let _ = app.action_done(
        &AppAction::materialize(vec!["gold/sales/revenue".to_owned()], None),
        &Ok("run abc123".to_owned()),
        Vec::new(),
    );
    let summary = app.screen_summary();
    assert_eq!(summary.marked_total, 2);
    assert!(summary.marked.contains(&"gold/sales/revenue".to_owned()));
    assert_eq!(summary.recent.len(), 2);
    assert!(
        summary.recent[0].contains("Materialize gold/sales/revenue → run abc123"),
        "{:?}",
        summary.recent
    );
    assert!(
        summary.recent[1].contains("declined: Materialize 2 assets"),
        "{:?}",
        summary.recent
    );
}

/// Random keys, clicks, drags and scrolls at random sizes: no panics.
/// `BDAG_FUZZ_STEPS=200000 cargo test -p bdag_app random_input -- --nocapture`
/// runs longer.
#[test]
#[allow(
    clippy::too_many_lines,
    clippy::many_single_char_names,
    clippy::cast_possible_truncation
)] // a random walk over every kind of input; casts of small modular values
fn random_input_never_panics() {
    use bmux_tui::event::{MouseButton, MouseEvent, MouseEventKind, MouseModifiers};
    use std::fmt::Write as _;
    let steps: usize = std::env::var("BDAG_FUZZ_STEPS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4000);
    let mut seed: u64 = std::env::var("BDAG_FUZZ_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0x9e37_79b9_7f4a_7c15);
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let sizes = [
        (20u16, 8u16),
        (44, 14),
        (80, 24),
        (120, 36),
        (160, 44),
        (220, 60),
    ];
    let chars: Vec<char> =
        "abcdefghijklmnoprstuvwxyzABCDEFGHIJKLMNOPRSTUVWXYZ0123456789:/?[]{}+-=<>.,* "
            .chars()
            .collect();
    let specials = [
        KeyCode::Enter,
        KeyCode::Escape,
        KeyCode::Tab,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::Backspace,
        KeyCode::Delete,
        KeyCode::F(10),
    ];
    for start in 0..2 {
        let mut app = if start == 0 {
            app_with_data("staging")
        } else {
            app_with_big_graph()
        };
        let mut size = sizes[3];
        let mut history: Vec<String> = Vec::new();
        for step in 0..steps {
            let roll = next() % 100;
            if roll < 3 {
                size = sizes[(next() % sizes.len() as u64) as usize];
                history.push(format!("size {size:?}"));
            }
            let (w, h) = size;
            let modifiers = |r: u64| Modifiers {
                shift: r & 1 == 1,
                ctrl: r & 0b110 == 0b110,
                alt: r & 0b1_1000 == 0b1_1000,
                ..Modifiers::NONE
            };
            let event = if roll < 45 {
                let c = chars[(next() % chars.len() as u64) as usize];
                Some(Event::Key(KeyStroke {
                    key: KeyCode::Char(c),
                    modifiers: modifiers(next() % 64 * u64::from(next() % 4 == 0)),
                }))
            } else if roll < 65 {
                Some(Event::Key(KeyStroke {
                    key: specials[(next() % specials.len() as u64) as usize],
                    modifiers: modifiers(next() % 64 * u64::from(next() % 4 == 0)),
                }))
            } else if roll < 95 {
                let kind = match next() % 9 {
                    0 | 1 => MouseEventKind::Down(MouseButton::Left),
                    2 => MouseEventKind::Down(MouseButton::Right),
                    3 => MouseEventKind::Up(MouseButton::Left),
                    4 => MouseEventKind::Drag(MouseButton::Left),
                    5 => MouseEventKind::ScrollUp,
                    6 => MouseEventKind::ScrollDown,
                    _ => MouseEventKind::Move,
                };
                let x = (next() % u64::from(w)) as u16;
                let y = (next() % u64::from(h)) as u16;
                let m = next() % 8;
                Some(Event::Mouse(
                    MouseEvent::new(kind, bmux_tui::geometry::Point::new(x, y)).with_modifiers(
                        MouseModifiers {
                            shift: m == 1,
                            ctrl: m == 2,
                            alt: m == 3,
                        },
                    ),
                ))
            } else {
                None
            };
            let label = event
                .as_ref()
                .map_or_else(|| "tick".to_owned(), |e| format!("{e:?}"));
            history.push(label);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                match &event {
                    Some(e) => {
                        let _ = app.on_event(e);
                    }
                    None => {
                        let _ = app.on_tick();
                    }
                }
                // A launch dialog waiting for data gets some.
                if let Some(Modal::Launch(l)) = &app.modal
                    && l.plan.is_none()
                {
                    let assets = l.assets.clone();
                    let spaces = assets
                        .iter()
                        .map(|k| {
                            daily_space(
                                k,
                                &[
                                    PartitionState::Missing,
                                    PartitionState::Failed,
                                    PartitionState::Materialized,
                                ],
                            )
                        })
                        .collect();
                    load_launch(&mut app, spaces);
                }
                let _ = screen(&mut app, w, h);
            }));
            if let Err(payload) = result {
                let message = payload
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                    .unwrap_or_default();
                let mut trail = String::new();
                for line in history.iter().rev().take(25).rev() {
                    let _ = writeln!(trail, "  {line}");
                }
                panic!("panic at step {step} (start {start}): {message}\nlast events:\n{trail}");
            }
        }
    }
}

#[test]
fn tests_never_open_a_browser_or_touch_the_clipboard() {
    let mut app = app_with_data("staging");
    let _ = crate::outside::recorded();
    let _ = app.on_event(&ch('o'));
    let _ = app.on_event(&ch('y'));
    let done = crate::outside::recorded();
    assert!(done.iter().any(|d| d.starts_with("open http")), "{done:?}");
    assert!(done.iter().any(|d| d.starts_with("copy ")), "{done:?}");
}

#[test]
fn a_smaller_asset_graph_keeps_the_selection_and_draws() {
    let mut app = app_with_big_graph();
    let _ = app.on_event(&ch('V'));
    let _ = screen(&mut app, 160, 44);
    let keep = AssetKey::parse("gold/revenue");
    app.assets.marked.insert(graph_index(&app, "gold/revenue"));
    // A deploy removed most assets: the old layout's indices run past the
    // new graph's end.
    let nodes: Vec<AssetNode> = app
        .graph()
        .unwrap()
        .nodes()
        .iter()
        .filter(|n| {
            n.asset_key.to_slash().starts_with("gold/") || n.asset_key.to_slash() == "dims/calendar"
        })
        .cloned()
        .collect();
    let _ = app.on_message(Msg::Graph(Ok(nodes)));
    // The selection follows its key into the new graph.
    let new_index = app.graph().unwrap().index(&keep).unwrap();
    assert_eq!(
        app.assets.marked.iter().copied().collect::<Vec<_>>(),
        [new_index]
    );
    let frame = screen(&mut app, 160, 44);
    assert!(
        frame.contains("gold/revenue") || frame.contains("revenue"),
        "{frame}"
    );
}

#[test]
fn a_failed_partition_load_says_why_and_offers_a_retry() {
    let mut app = app_with_data("staging");
    let _ = app.go(Target::Asset {
        key: "silver/eu/orders/orders_daily".to_owned(),
    });
    let _ = app.on_event(&ch('m'));
    let request = app.launch_requests;
    let _ = app.partition_spaces_loaded(
        request,
        Err("HTTP 504: gateway timeout: Dagster took too long to answer".to_owned()),
    );
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("gateway timeout"), "{frame}");
    assert!(frame.contains("retry (r)"), "{frame}");
    let retry = app
        .regions
        .borrow()
        .launch
        .iter()
        .find(|(h, _)| *h == crate::launch::Hit::Retry)
        .map(|(_, r)| *r)
        .expect("a retry button");
    // The button retries in place (tests have no client to load with).
    let _ = app.on_event(&click_at(retry.x + 1, retry.y));
    assert!(matches!(app.modal, Some(Modal::Launch(_))));
}

#[test]
fn filters_say_what_they_cannot_use() {
    let mut app = app_with_data("staging");
    app.assets.filter.set("group:sales colour:red");
    let _ = app.recompute_assets();
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("⚠ unknown filter `colour:`"), "{frame}");
    app.tab = Screen::Runs;
    app.runs.filter.set("failure or success");
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("every term must match"), "{frame}");
    app.runs.filter.set("failure and job:x");
    let frame = screen(&mut app, 160, 44);
    assert!(!frame.contains('⚠'), "{frame}");
}

#[test]
fn column_filters_fetch_schemas_once_and_use_them() {
    use bdag_client::models::{AssetSchema, SchemaColumn};
    let mut app = app_with_data("staging");
    app.assets.filter.set("column:customer_id");
    let _ = app.recompute_assets();
    assert!(app.schemas_loading || app.client.is_none());
    assert!(app.assets.visible.is_empty(), "no schemas yet: nothing");
    let key = app.graph().unwrap().nodes()[0].asset_key.clone();
    let schemas = std::collections::BTreeMap::from([(
        key.clone(),
        AssetSchema {
            table_name: Some("analytics.orders".to_owned()),
            columns: vec![SchemaColumn {
                name: "customer_id".to_owned(),
                tags: Vec::new(),
            }],
        },
    )]);
    let _ = app.on_message(Msg::Schemas(Ok(schemas)));
    assert!(!app.schemas_loading);
    let visible: Vec<_> = app
        .assets
        .visible
        .iter()
        .map(|i| app.graph().unwrap().nodes()[*i].asset_key.clone())
        .collect();
    assert_eq!(visible, [key]);
    // A new graph drops them, to be fetched again when needed.
    let nodes = app.graph().unwrap().nodes().to_vec();
    let _ = app.on_message(Msg::Graph(Ok(nodes)));
    assert!(app.schemas.is_none());
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        let _ = app.on_event(&ch(c));
    }
}

#[test]
fn clicking_elsewhere_leaves_the_filter_so_keys_act_again() {
    let mut app = app_with_data("staging");
    let _ = app.on_event(&ch('/'));
    type_text(&mut app, "group:sales");
    let _ = screen(&mut app, 160, 44);
    assert!(app.assets.filter_editing);
    // Click a row of the asset list.
    let list = app
        .regions
        .borrow()
        .lists
        .iter()
        .find(|l| l.kind == crate::state::ListKind::Assets)
        .copied()
        .expect("asset list");
    let _ = app.on_event(&click_at(list.rect.x + 2, list.rect.y));
    assert!(!app.assets.filter_editing, "the click left the filter");
    assert_eq!(app.assets.filter.value(), "group:sales", "and kept it");
    // Keys act again instead of typing.
    let _ = app.on_event(&ch('j'));
    assert_eq!(app.assets.filter.value(), "group:sales");
    assert_eq!(app.recent_asset_filters, ["group:sales"]);
}

#[test]
fn the_filter_helper_suggests_completes_and_remembers() {
    let mut app = app_with_data("staging");
    let _ = app.on_event(&ch('/'));
    // Empty: examples from the deployment's own names.
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("Filter help"), "{frame}");
    assert!(frame.contains("materialized:>20h"), "{frame}");
    assert!(
        app.filter_help
            .items
            .iter()
            .any(|s| s.label.starts_with("group:")),
        "{:?}",
        app.filter_help.items
    );
    // A field's values, with counts.
    type_text(&mut app, "gro");
    assert_eq!(app.filter_help.items[0].label, "group:");
    let _ = app.on_event(&key(KeyCode::Tab));
    assert_eq!(app.assets.filter.value(), "group:");
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("group:sales"), "{frame}");
    assert!(frame.contains("assets"), "{frame}");
    // Choose with the keyboard, then complete.
    type_text(&mut app, "sal");
    let _ = app.on_event(&key(KeyCode::Tab));
    assert_eq!(app.assets.filter.value(), "group:sales ");
    let narrowed = app.assets.visible.len();
    assert!(narrowed > 0 && narrowed < app.graph().unwrap().len());
    // A word suggests the values that contain it.
    type_text(&mut app, "o");
    assert!(
        app.filter_help.items.iter().any(|s| s.label == "or"),
        "{:?}",
        app.filter_help.items
    );
    // A click on a suggestion uses it.
    let _ = app.on_event(&key(KeyCode::Backspace));
    type_text(&mut app, "stat");
    let _ = screen(&mut app, 160, 44);
    // Row 0 is the filter as typed; the first suggestion is row 1.
    let (_, rect) = app.regions.borrow().suggestions[1];
    let _ = app.on_event(&click_at(rect.x + 3, rect.y));
    assert!(app.assets.filter_editing, "still typing");
    assert_eq!(app.assets.filter.value(), "group:sales status:");
    // Done: remembered, and offered next time the box is empty.
    let _ = app.on_event(&key(KeyCode::Backspace));
    for _ in 0.."status".len() {
        let _ = app.on_event(&key(KeyCode::Backspace));
    }
    let _ = app.on_event(&key(KeyCode::Enter));
    assert!(!app.assets.filter_editing);
    assert_eq!(app.recent_asset_filters, ["group:sales"]);
    let _ = app.on_event(&ch('/'));
    let _ = app.on_event(&key(KeyCode::Escape));
    let _ = app.on_event(&ch('/'));
    assert_eq!(app.filter_help.items[0].label, "group:sales");
    assert_eq!(app.filter_help.items[0].detail, "recent");
}

#[test]
fn the_runs_filter_helper_offers_run_terms() {
    let mut app = app_with_data("staging");
    app.tab = Screen::Runs;
    let _ = app.on_event(&ch('/'));
    assert!(app.filter_help.items.iter().any(|s| s.label == "running"));
    type_text(&mut app, "status:queued,ru");
    assert_eq!(app.filter_help.items[0].label, "status:queued,running");
    let _ = app.on_event(&key(KeyCode::Tab));
    assert_eq!(app.runs.filter.value(), "status:queued,running ");
    type_text(&mut app, "cre");
    assert_eq!(app.filter_help.items[0].label, "created:");
}

#[test]
fn clicking_the_graph_leaves_the_filter() {
    let mut app = app_with_data("staging");
    let _ = app.on_event(&ch('V'));
    let _ = screen(&mut app, 160, 44);
    let _ = app.on_event(&ch('/'));
    type_text(&mut app, "group:sales");
    let frame = screen(&mut app, 160, 44);
    if std::env::var("BDAG_SHOW_FRAMES").is_ok() {
        println!("{frame}");
    }
    let _ = app.on_event(&click_at(100, 12));
    assert!(!app.assets.filter_editing);
    let _ = app.on_event(&ch('l'));
    let _ = app.on_event(&ch('0'));
    assert_eq!(app.assets.filter.value(), "group:sales");
}

#[test]
fn arrows_choose_and_enter_uses_the_highlighted_row() {
    let mut app = app_with_data("staging");
    let _ = app.on_event(&ch('/'));
    type_text(&mut app, "group:");
    let frame = screen(&mut app, 160, 44);
    assert!(
        frame.contains("▸ group:"),
        "the filter as typed comes first: {frame}"
    );
    assert_eq!(app.filter_pick, 0);
    // Down to a suggestion; Enter uses it and keeps the filter open.
    let _ = app.on_event(&key(KeyCode::Down));
    assert_eq!(app.filter_pick, 1);
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("enter  use"), "{frame}");
    let chosen = app.filter_help.items[0].text.clone();
    let _ = app.on_event(&key(KeyCode::Enter));
    assert_eq!(app.assets.filter.value(), chosen);
    assert!(app.assets.filter_editing);
    assert_eq!(app.filter_pick, 0, "back on the filter as typed");
    // Up stops at the first row; Enter there finishes.
    let _ = app.on_event(&key(KeyCode::Down));
    let _ = app.on_event(&key(KeyCode::Up));
    let _ = app.on_event(&key(KeyCode::Up));
    assert_eq!(app.filter_pick, 0);
    let _ = app.on_event(&key(KeyCode::Enter));
    assert!(!app.assets.filter_editing);
    assert_eq!(app.assets.filter.value(), chosen);
}

#[test]
fn hovering_a_suggestion_highlights_it_for_enter() {
    let mut app = app_with_data("staging");
    let _ = app.on_event(&ch('/'));
    type_text(&mut app, "kin");
    let _ = screen(&mut app, 160, 44);
    let (_, rect) = app.regions.borrow().suggestions[1];
    let _ = app.on_event(&Event::Mouse(bmux_tui::event::MouseEvent::new(
        bmux_tui::event::MouseEventKind::Move,
        bmux_tui::geometry::Point::new(rect.x + 3, rect.y),
    )));
    assert_eq!(app.filter_pick, 1);
    let _ = app.on_event(&key(KeyCode::Enter));
    assert_eq!(app.assets.filter.value(), "kind:");
}

#[test]
fn saved_filters_save_apply_reference_and_delete() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_data("staging");
    app.panes.state_file = Some(dir.path().join("state.toml"));
    // Save the current filter under a label.
    app.assets.filter.set("group:sales");
    let _ = app.recompute_assets();
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("☆ save"), "{frame}");
    let _ = app.on_event(&key_with(
        KeyCode::Char('s'),
        Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        },
    ));
    assert!(matches!(app.modal, Some(Modal::FilterEditor(_))));
    type_text(&mut app, "sales");
    if std::env::var("BDAG_SHOW_FRAMES").is_ok() {
        println!("{}", screen(&mut app, 120, 36));
    }
    let _ = app.on_event(&key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.saved_filters.len(), 1);
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("★ sales"), "{frame}");
    // Kept in the state file, for every environment.
    let file = crate::session::read(&dir.path().join("state.toml"));
    assert_eq!(file.filters, app.saved_filters);
    // @sales in another filter.
    let sales: Vec<usize> = app.assets.visible.clone();
    app.assets.filter.set("@sales or group:billing");
    let _ = app.recompute_assets();
    assert!(app.assets.visible.len() > sales.len());
    assert!(sales.iter().all(|i| app.assets.visible.contains(i)));
    app.assets.filter.set("@nope");
    let _ = app.recompute_assets();
    assert_eq!(app.assets.visible.len(), 0);
    assert_eq!(
        crate::nav::filter_problems(&app),
        ["no saved filter `@nope`"]
    );
    // The helper offers it, alone or as a reference.
    app.assets.filter.clear();
    let _ = app.on_event(&ch('/'));
    assert_eq!(app.filter_help.items[0].label, "★ sales");
    type_text(&mut app, "kind:x @sa");
    assert_eq!(app.filter_help.items[0].label, "@sales");
    let _ = app.on_event(&key(KeyCode::Escape));
    // Applied from the palette, from another screen.
    app.tab = Screen::Runs;
    let _ = app.apply_favorite(bdag_config::FilterScreen::Assets, "sales");
    assert_eq!(app.tab, Screen::Assets);
    assert_eq!(app.assets.filter.value(), "group:sales");
    // The saved filters panel lists it; d twice deletes it.
    let _ = app.on_event(&key_with(
        KeyCode::Char('f'),
        Modifiers {
            alt: true,
            ..Modifiers::NONE
        },
    ));
    assert!(
        matches!(app.modal, Some(Modal::Favorites(_))),
        "{:?}",
        app.modal
    );
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("★ sales"), "{frame}");
    let _ = app.on_event(&ch('d'));
    assert_eq!(app.saved_filters.len(), 1, "the first press only arms");
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("again to delete"), "{frame}");
    let _ = app.on_event(&ch('d'));
    assert_eq!(app.saved_filters.len(), 0);
}

#[test]
fn declared_filters_apply_and_cannot_be_overwritten() {
    let mut app = app_with_data("staging");
    app.config.filters.assets.insert(
        "eu".to_owned(),
        bdag_config::SavedFilter {
            filter: "location:ingest_eu".to_owned(),
            description: Some("the EU ingest".to_owned()),
            envs: Vec::new(),
        },
    );
    app.config.filters.assets.insert(
        "prod-only".to_owned(),
        bdag_config::SavedFilter {
            filter: "group:x".to_owned(),
            description: None,
            envs: vec!["prod".to_owned()],
        },
    );
    let labels: Vec<String> = app
        .favorites(bdag_config::FilterScreen::Assets)
        .into_iter()
        .map(|f| f.label)
        .collect();
    assert_eq!(labels, ["eu"], "prod-only is not for staging");
    app.assets.filter.set("@eu");
    let _ = app.recompute_assets();
    assert_eq!(app.assets.visible.len(), 3);
    // Saving under a declared label is refused, in the editor.
    app.assets.filter.set("group:sales");
    let _ = app.on_event(&key_with(
        KeyCode::Char('s'),
        Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        },
    ));
    type_text(&mut app, "eu");
    let _ = app.on_event(&key(KeyCode::Enter));
    assert_eq!(app.saved_filters.len(), 0);
    match &app.modal {
        Some(Modal::FilterEditor(editor)) => {
            assert!(
                editor
                    .error
                    .as_deref()
                    .unwrap_or_default()
                    .contains("declared")
            );
        }
        other => panic!("{other:?}"),
    }
}

fn key_with(code: KeyCode, modifiers: Modifiers) -> Event {
    Event::Key(KeyStroke {
        key: code,
        modifiers,
    })
}

#[test]
fn clicking_the_star_saves_or_lists() {
    let mut app = app_with_data("staging");
    app.assets.filter.set("group:sales");
    let _ = app.recompute_assets();
    let frame = screen(&mut app, 160, 44);
    let (row, line) = frame
        .lines()
        .enumerate()
        .find(|(_, l)| l.contains("☆ save"))
        .expect("the star");
    let col = line.chars().take_while(|c| *c != '☆').count();
    let _ = app.on_event(&click_at(
        u16::try_from(col).unwrap(),
        u16::try_from(row).unwrap(),
    ));
    assert!(
        matches!(app.modal, Some(Modal::FilterEditor(_))),
        "the save dialog: {:?}, editing {}",
        app.modal,
        app.assets.filter_editing
    );
    // Saved, the same spot lists the saved filters.
    type_text(&mut app, "sales");
    let _ = app.on_event(&key(KeyCode::Enter));
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("★ sales"), "{frame}");
    let _ = app.on_event(&click_at(
        u16::try_from(col).unwrap(),
        u16::try_from(row).unwrap(),
    ));
    assert!(
        matches!(app.modal, Some(Modal::Favorites(_))),
        "{:?}",
        app.modal
    );
}

#[test]
#[allow(clippy::too_many_lines)] // one story: edit, preview, rename, delete
fn the_editor_edits_renames_and_follows_references() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_data("staging");
    app.panes.state_file = Some(dir.path().join("state.toml"));
    let saved = |label: &str, filter: &str| crate::saved_filters::StoredFilter {
        screen: bdag_config::FilterScreen::Assets,
        label: label.to_owned(),
        filter: filter.to_owned(),
        description: None,
    };
    app.saved_filters = vec![
        saved("sales", "group:sales"),
        saved("both", "@sales or group:billing"),
    ];
    app.assets.filter.set("@sales");
    let _ = app.recompute_assets();
    // The panel: e edits the highlighted one.
    let _ = app.on_event(&key_with(
        KeyCode::Char('f'),
        Modifiers {
            alt: true,
            ..Modifiers::NONE
        },
    ));
    let _ = app.on_event(&ch('e'));
    let Some(Modal::FilterEditor(editor)) = &app.modal else {
        panic!("{:?}", app.modal)
    };
    assert_eq!(editor.original.as_deref(), Some("sales"));
    assert_eq!(editor.preview, "3 of 4 assets");
    let frame = screen(&mut app, 160, 44);
    if std::env::var("BDAG_SHOW_FRAMES").is_ok() {
        println!("{frame}");
    }
    assert!(frame.contains("Edit ★ sales"), "{frame}");
    assert!(frame.contains("3 of 4 assets"), "{frame}");
    // Nothing has the keyboard yet, so no filter helper.
    let Some(Modal::FilterEditor(editor)) = &app.modal else {
        panic!()
    };
    assert_eq!(editor.focus, None);
    assert!(!frame.contains("Filter help"), "{frame}");
    // Tab, tab: the label, then the filter.
    let _ = app.on_event(&key(KeyCode::Tab));
    let _ = app.on_event(&key(KeyCode::Tab));
    // Change the filter: the preview follows; a bad term is flagged.
    let _ = app.on_event(&key_with(
        KeyCode::Char('u'),
        Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        },
    ));
    type_text(&mut app, "colour:red");
    let Some(Modal::FilterEditor(editor)) = &app.modal else {
        panic!()
    };
    assert!(
        editor.problems[0].contains("unknown filter"),
        "{:?}",
        editor.problems
    );
    let _ = app.on_event(&key_with(
        KeyCode::Char('u'),
        Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        },
    ));
    type_text(&mut app, "group:sales kind:postgres");
    // Rename it and describe it.
    let _ = app.on_event(&key(KeyCode::Tab));
    type_text(&mut app, "postgres sales");
    let _ = app.on_event(&key(KeyCode::Tab));
    let _ = app.on_event(&key_with(
        KeyCode::Char('u'),
        Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        },
    ));
    type_text(&mut app, "sales-pg");
    let _ = app.on_event(&key(KeyCode::Enter));
    // Back in the panel, on it; references followed the rename.
    assert!(
        matches!(app.modal, Some(Modal::Favorites(_))),
        "{:?}",
        app.modal
    );
    assert_eq!(app.saved_filters[0].label, "sales-pg");
    assert_eq!(app.saved_filters[0].filter, "group:sales kind:postgres");
    assert_eq!(
        app.saved_filters[0].description.as_deref(),
        Some("postgres sales")
    );
    assert_eq!(app.saved_filters[1].filter, "@sales-pg or group:billing");
    assert_eq!(app.assets.filter.value(), "@sales-pg");
    let file = crate::session::read(&dir.path().join("state.toml"));
    assert_eq!(file.filters, app.saved_filters);
    // Clicking a row's edit button opens it; Delete removes it.
    let frame = screen(&mut app, 160, 44);
    if std::env::var("BDAG_SHOW_FRAMES").is_ok() {
        println!("{frame}");
    }
    let edit = app
        .regions
        .borrow()
        .favorites
        .iter()
        .find(|(h, _)| *h == crate::favorites_ui::Hit::Edit(1))
        .map(|(_, r)| *r)
        .unwrap();
    let _ = app.on_event(&click_at(edit.x + 1, edit.y));
    let Some(Modal::FilterEditor(editor)) = &app.modal else {
        panic!()
    };
    assert_eq!(editor.original.as_deref(), Some("both"));
    let _ = app.on_event(&key_with(
        KeyCode::Char('d'),
        Modifiers {
            alt: true,
            ..Modifiers::NONE
        },
    ));
    assert_eq!(app.saved_filters.len(), 1);
    assert!(matches!(app.modal, Some(Modal::Favorites(_))));
    // Escape closes the panel.
    let _ = app.on_event(&key(KeyCode::Escape));
    assert!(app.modal.is_none());
}

#[test]
fn the_editor_filter_field_has_the_filter_helper() {
    let mut app = app_with_data("staging");
    app.assets.filter.set("group:sales");
    let _ = app.on_event(&key_with(
        KeyCode::Char('s'),
        Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        },
    ));
    type_text(&mut app, "sales");
    // On the label: no helper.
    assert!(!app.filter_help_open());
    // Tab to the filter: the helper, under the field.
    let _ = app.on_event(&key(KeyCode::Tab));
    assert!(app.filter_help_open());
    type_text(&mut app, " gro");
    let frame = screen(&mut app, 160, 44);
    if std::env::var("BDAG_SHOW_FRAMES").is_ok() {
        println!("{frame}");
    }
    assert!(frame.contains("Filter help"), "{frame}");
    assert_eq!(app.filter_help.items[0].label, "group:");
    // Tab completes; down and enter choose a value.
    let _ = app.on_event(&key(KeyCode::Tab));
    let _ = app.on_event(&key(KeyCode::Down));
    let _ = app.on_event(&key(KeyCode::Enter));
    let Some(Modal::FilterEditor(editor)) = &app.modal else {
        panic!()
    };
    assert!(
        editor.filter.value().starts_with("group:sales group:"),
        "{}",
        editor.filter.value()
    );
    assert!(editor.filter.value().len() > "group:sales group:".len());
    // Nothing more to complete: tab moves on to the description.
    let _ = app.on_event(&key(KeyCode::Tab));
    let Some(Modal::FilterEditor(editor)) = &app.modal else {
        panic!()
    };
    assert_eq!(
        editor.focus,
        Some(crate::favorites_ui::EditorField::Description)
    );
    assert!(!app.filter_help_open());
    // Enter there saves.
    let _ = app.on_event(&key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.saved_filters[0].label, "sales");
}

#[test]
fn escape_in_the_editor_leaves_the_field_first() {
    let mut app = app_with_data("staging");
    app.saved_filters = vec![crate::saved_filters::StoredFilter {
        screen: bdag_config::FilterScreen::Assets,
        label: "sales".to_owned(),
        filter: "group:sales".to_owned(),
        description: None,
    }];
    let _ = app.on_event(&key_with(
        KeyCode::Char('f'),
        Modifiers {
            alt: true,
            ..Modifiers::NONE
        },
    ));
    let _ = app.on_event(&ch('e'));
    // Click the filter field: it takes the keyboard, the helper opens.
    let _ = screen(&mut app, 160, 44);
    let field = app
        .regions
        .borrow()
        .favorites
        .iter()
        .find(|(h, _)| {
            *h == crate::favorites_ui::Hit::Field(crate::favorites_ui::EditorField::Filter)
        })
        .map(|(_, r)| *r)
        .unwrap();
    let _ = app.on_event(&click_at(field.x + 3, field.y));
    assert!(app.filter_help_open());
    // Escape: only the field (and its helper) let go.
    let _ = app.on_event(&key(KeyCode::Escape));
    assert!(!app.filter_help_open());
    let Some(Modal::FilterEditor(editor)) = &app.modal else {
        panic!("{:?}", app.modal)
    };
    assert_eq!(editor.focus, None);
    assert_eq!(editor.filter.value(), "group:sales", "nothing cleared");
    // Escape again: back to the panel; again: closed.
    let _ = app.on_event(&key(KeyCode::Escape));
    assert!(
        matches!(app.modal, Some(Modal::Favorites(_))),
        "{:?}",
        app.modal
    );
    let _ = app.on_event(&key(KeyCode::Escape));
    assert!(app.modal.is_none());
}

#[test]
fn assistant_launches_at_once_share_one_confirmation() {
    use bdag_assistant_models::AppAction;
    let mut app = app_with_data("staging");
    let materialize = |key: &str, partition: Option<&str>| AppAction::Materialize {
        assets: vec![key.to_owned()],
        partition: partition.map(str::to_owned),
        tags: std::collections::BTreeMap::new(),
        config: None,
    };
    let (tx1, mut rx1) = tokio::sync::oneshot::channel();
    let (tx2, mut rx2) = tokio::sync::oneshot::channel();
    let (tx3, mut rx3) = tokio::sync::oneshot::channel();
    let _ = app.request_action(materialize("gold/sales/revenue", None), Some(tx1));
    let _ = app.request_action(materialize("silver/eu/billing/invoices", None), Some(tx2));
    // A partitioned one without its partition can't join: refused, alone.
    let _ = app.request_action(
        materialize("silver/eu/orders/orders_daily", None),
        Some(tx3),
    );
    assert!(rx3.try_recv().unwrap().unwrap_err().contains("partitioned"));
    match &app.modal {
        Some(Modal::Confirm(c)) => {
            assert_eq!(c.replies.len(), 2);
            assert_eq!(c.title, "Launch 2 requests together");
            match &c.action {
                AppAction::Batch { actions, .. } => assert_eq!(actions.len(), 2),
                other => panic!("{other:?}"),
            }
        }
        other => panic!("{other:?}"),
    }
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("gold/sales/revenue"), "{frame}");
    assert!(frame.contains("silver/eu/billing/invoices"), "{frame}");
    // One answer for both.
    let _ = app.cancel_action();
    assert!(rx1.try_recv().unwrap().unwrap_err().contains("declined"));
    assert!(rx2.try_recv().unwrap().unwrap_err().contains("declined"));
}

#[test]
fn every_launched_run_is_followed_and_failures_reported() {
    let mut app = app_with_data("staging");
    let action = bdag_assistant_models::AppAction::Batch {
        title: "Launch 3 runs".to_owned(),
        actions: Vec::new(),
    };
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let _ = app.action_done(
        &action,
        &Ok("run r1; run r2; failed: Materialize x: boom".to_owned()),
        vec![tx],
    );
    assert!(app.watched.contains_key("r1") && app.watched.contains_key("r2"));
    let answer = rx.try_recv().unwrap().unwrap();
    assert!(
        answer["result"]
            .as_str()
            .unwrap()
            .contains("failed: Materialize x")
    );
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("failed: Materialize x"), "{frame}");
}

#[test]
fn assistant_materialize_calls_at_once_join_one_confirmation() {
    let mut app = app_with_data("staging");
    let ask = |app: &mut App, asset: &str, partition: Option<&str>| {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let _ = app.answer_host(bdag_assistant_models::HostRequest {
            query: bdag_assistant_models::HostQuery::Launch(bdag_assistant_models::LaunchRequest {
                assets: vec![asset.to_owned()],
                partitions: partition.into_iter().map(str::to_owned).collect(),
                ..bdag_assistant_models::LaunchRequest::default()
            }),
            reply: tx,
        });
        rx
    };
    let mut first = ask(&mut app, "gold/sales/revenue", None);
    let mut second = ask(&mut app, "silver/eu/billing/invoices", None);
    // A partitioned asset naming its partition joins too.
    let mut third = ask(
        &mut app,
        "silver/eu/orders/orders_daily",
        Some("2026-11-02"),
    );
    // One that names none can't: it needs the launch dialog.
    let mut fourth = ask(&mut app, "silver/eu/orders/orders_daily", None);
    assert!(
        fourth
            .try_recv()
            .unwrap()
            .unwrap_err()
            .contains("bdag.launch_runs")
    );
    match &app.modal {
        Some(Modal::Confirm(c)) => {
            assert_eq!(c.replies.len(), 3, "{}", c.title);
            assert_eq!(c.title, "Launch 3 requests together");
        }
        other => panic!("{other:?}"),
    }
    let _ = app.cancel_action();
    for rx in [&mut first, &mut second, &mut third] {
        assert!(rx.try_recv().unwrap().unwrap_err().contains("declined"));
    }
}

/// Typing a filter in the graph, then what arrives over the next seconds:
/// `BDAG_PREVIEW_ENV=<env> BDAG_PREVIEW_FILTER='tag:state=MA' cargo test -p bdag_app live_filter_over_time -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs network access to a Dagster env"]
async fn live_filter_over_time() {
    let env = std::env::var("BDAG_PREVIEW_ENV").ok();
    let filter = std::env::var("BDAG_PREVIEW_FILTER").unwrap_or_else(|_| "tag:state=MA".to_owned());
    let mut app = App::new(live_launch(env.as_deref()));
    let client = app.client.clone().expect("client");
    let e = |e: bdag_client::ClientError| e.to_string();
    let graph = client.asset_graph().await;
    println!(
        "graph: {}",
        graph
            .as_ref()
            .map_or_else(|e| format!("error {e}"), |n| format!("{} assets", n.len()))
    );
    let _ = app.on_message(Msg::Graph(graph.map_err(e)));
    app.tab = Screen::Assets;
    app.assets.filter.clear();
    let _ = app.recompute_assets();
    let _ = app.toggle_graph();
    let _ = render_to_text(&mut app, 170, 45);
    let report = |app: &mut App, when: &str| {
        let frame = render_to_text(app, 170, 45).join("\n");
        println!(
            "{when:<28} visible {:>5}  layout nodes {:>5}  editing {}  no-match shown {}",
            app.assets.visible.len(),
            app.assets
                .graph
                .layout
                .as_ref()
                .map_or(0, |l| l.nodes.len()),
            app.assets.filter_editing,
            frame.contains("No assets match")
        );
    };
    let _ = app.on_event(&ch('/'));
    for c in filter.chars() {
        let _ = app.on_event(&ch(c));
    }
    report(&mut app, "typed");
    for _ in 0..40 {
        let _ = app.on_message(Msg::Tick);
    }
    report(&mut app, "after ticks (typing)");
    let _ = app.on_event(&key(KeyCode::Enter));
    report(&mut app, "enter");
    for round in 0..3 {
        for _ in 0..40 {
            let _ = app.on_message(Msg::Tick);
        }
        let keys = app.graph_status_keys();
        let latest = client.assets_latest(&keys).await;
        let _ = app.on_message(Msg::Latest(keys, latest.map_err(e)));
        report(&mut app, &format!("latest #{round}"));
    }
    let graph = client.asset_graph().await;
    let _ = app.on_message(Msg::Graph(graph.map_err(e)));
    report(&mut app, "graph reloaded");
    for _ in 0..40 {
        let _ = app.on_message(Msg::Tick);
    }
    report(&mut app, "after ticks");
}

#[test]
fn the_graph_follows_a_small_filter_while_it_is_typed() {
    let mut app = app_with_big_graph();
    let _ = app.on_event(&ch('V'));
    let _ = screen(&mut app, 160, 44);
    let all = app.assets.graph.layout.as_ref().unwrap().nodes.len();
    let _ = app.on_event(&ch('/'));
    for c in "group:sales".chars() {
        let _ = app.on_event(&ch(c));
    }
    // Still typing, no pause yet: the layout is already the new selection.
    assert!(app.assets.filter_editing);
    let layout = app.assets.graph.layout.as_ref().unwrap();
    assert_eq!(layout.nodes.len(), app.assets.visible.len());
    assert!(layout.nodes.len() < all);
    // A filter that matches nothing says so at once.
    for c in " nothing-matches-this".chars() {
        let _ = app.on_event(&ch(c));
    }
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("No assets match"), "{frame}");
}

#[test]
fn focus_with_nothing_selected_fits_the_marked_assets_or_everything() {
    let mut app = graph_app();
    let _ = screen(&mut app, 160, 44);
    app.assets.graph.deselected = true;
    app.assets.rows.selected = usize::MAX;
    // Fit everything, as `0` would: zoom in first so the fit is a change.
    for _ in 0..4 {
        let _ = app.on_event(&ch('+'));
    }
    let zoomed = app.assets.graph.plane.target().zoom;
    assert!(app.graph_selected().is_none(), "nothing selected");
    let _ = app.on_event(&ch('.'));
    let focused = app.assets.graph.plane.target();
    let _ = app.on_event(&ch('0'));
    assert_eq!(
        app.assets.graph.plane.target(),
        focused,
        "the same as fitting everything"
    );
    assert!(focused.zoom < zoomed);
    // With marked assets, it fits those: closer in than everything.
    app.assets.marked.insert(graph_index(&app, "gold/revenue"));
    let _ = app.on_event(&ch('.'));
    assert!(app.assets.graph.plane.target().zoom > focused.zoom);
}

#[test]
fn the_graph_canvas_grabs_and_its_nodes_point() {
    use bmux_tui::pointer::{PointerIntent, PointerShape};
    let mut app = graph_app();
    let _ = screen(&mut app, 160, 44);
    let v = app.assets.graph.plane.viewport();
    // An empty corner of the canvas: the open hand.
    let corner = (v.x + 1, v.bottom() - 2);
    let at = |app: &mut App, (x, y): (u16, u16)| crate::pointer_at(app, 160, 44, x, y);
    assert_eq!(
        at(&mut app, corner),
        PointerIntent::Shape(PointerShape::Grab)
    );
    // A node: the hand pointer.
    let (nx, ny) = node_cell(&mut app, "gold/revenue");
    assert_eq!(
        at(&mut app, (nx, ny)),
        PointerIntent::Shape(PointerShape::Pointer)
    );
    // Dragging the canvas: the closed hand.
    let _ = app.on_event(&Event::Mouse(bmux_tui::event::MouseEvent::new(
        bmux_tui::event::MouseEventKind::Down(bmux_tui::event::MouseButton::Left),
        bmux_tui::geometry::Point::new(corner.0, corner.1),
    )));
    assert_eq!(
        at(&mut app, corner),
        PointerIntent::Shape(PointerShape::Grabbing)
    );
}

#[test]
fn only_the_hovered_node_shows_its_whole_name() {
    let mut app = graph_app();
    let _ = app.go(Target::Asset {
        key: "gold/revenue".to_owned(),
    });
    // Zoomed out until names are shortened (pills), not dots.
    for _ in 0..3 {
        let _ = app.on_event(&ch('-'));
    }
    app.assets.graph.plane.settle();
    app.assets.graph.input.clear_hover();
    // The canvas only, without the selection chip (it names the selection).
    let canvas = |app: &mut App| -> String {
        let frame = screen(app, 160, 44);
        let v = app.assets.graph.plane.viewport();
        frame
            .lines()
            .skip(usize::from(v.y))
            .take(usize::from(v.height))
            .filter(|l| !l.contains("details"))
            .map(|l| {
                l.chars()
                    .skip(usize::from(v.x))
                    .take(usize::from(v.width))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let shown = canvas(&mut app);
    assert!(app.selected_asset().is_some());
    assert!(shown.contains("reve…"), "its short label shows\n{shown}");
    assert!(
        !shown.contains("gold/revenue"),
        "the selection alone keeps its short label\n{shown}"
    );
    let layout = app.assets.graph.layout.clone().unwrap();
    // Point at it.
    let pos = layout.position(graph_index(&app, "gold/revenue")).unwrap();
    let (wx, wy) = layout.center(pos);
    let (sx, sy) = app.assets.graph.plane.to_screen(wx, wy);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // on screen
    let _ = app.on_event(&mouse_with(
        bmux_tui::event::MouseEventKind::Move,
        sx as u16,
        sy as u16,
        false,
        false,
    ));
    assert_eq!(app.assets.graph.hover(), Some(pos));
    let shown = canvas(&mut app);
    assert!(
        shown.contains("gold/revenue"),
        "hovered: the whole key\n{shown}"
    );
}

#[test]
fn a_click_on_the_widened_name_of_the_hovered_node_selects_it() {
    use bmux_tui::event::{MouseButton, MouseEventKind};
    let mut app = graph_app();
    let layout = app.assets.graph.layout.clone().unwrap();
    let pos = layout
        .position(graph_index(&app, "bronze/apac/shipments_raw"))
        .unwrap();
    // Pills, whose short labels are cut.
    app.assets.graph.focus(pos, Some(0.4));
    app.assets.graph.plane.settle();
    let _ = screen(&mut app, 160, 44);
    let (wx, wy) = layout.center(pos);
    let (sx, sy) = app.assets.graph.plane.to_screen(wx, wy);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // on screen
    let (x, y) = (sx as u16, sy as u16);
    let _ = app.on_event(&mouse_with(MouseEventKind::Move, x, y, false, false));
    let _ = screen(&mut app, 160, 44);
    assert_eq!(app.assets.graph.hover(), Some(pos));
    // The pill grows to the whole key; past its box, the pointer still hits it.
    let expanded = *app.assets.graph.expanded.first().expect("drawn widened");
    let rect = app.assets.graph.rect(pos).unwrap();
    let (right, _) = app.assets.graph.plane.to_screen(rect.right(), wy);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // on screen
    let box_end = right.ceil() as u16;
    let past = (box_end + 1).min(expanded.rect.right() - 1);
    assert!(past >= box_end, "the name reaches past the box");
    // Clickable there, so it takes the hand pointer, not the canvas grab.
    assert_eq!(
        crate::pointer_at(&mut app, 160, 44, past, y),
        bmux_tui::pointer::PointerIntent::Shape(bmux_tui::pointer::PointerShape::Pointer),
        "the widened cells point"
    );
    assert_ne!(
        app.assets
            .graph
            .plane
            .item_at(&app.assets.graph.index, past, y),
        Some(crate::graph_view::item(pos)),
        "outside the node's box"
    );
    let _ = app.on_event(&mouse_with(
        MouseEventKind::Down(MouseButton::Left),
        past,
        y,
        false,
        false,
    ));
    let _ = app.on_event(&mouse_with(
        MouseEventKind::Up(MouseButton::Left),
        past,
        y,
        false,
        false,
    ));
    assert_eq!(
        app.selected_asset().map(AssetKey::to_slash).as_deref(),
        Some("bronze/apac/shipments_raw")
    );
}

#[test]
fn the_selection_drawn_over_a_widened_name_takes_the_pointer_there() {
    use crate::graph_view::item;
    use bmux_tui::event::{MouseButton, MouseEventKind};
    let mut app = graph_app();
    let layout = app.assets.graph.layout.clone().unwrap();
    // Pills (short labels cut), centered on `pos`, with the pointer on it.
    let hover = |app: &mut App, pos: usize| {
        app.assets.graph.focus(pos, Some(0.4));
        app.assets.graph.plane.settle();
        let _ = screen(app, 160, 44);
        let (wx, wy) = layout.center(pos);
        let (sx, sy) = app.assets.graph.plane.to_screen(wx, wy);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // on screen
        let _ = app.on_event(&mouse_with(
            MouseEventKind::Move,
            sx as u16,
            sy as u16,
            false,
            false,
        ));
        let _ = screen(app, 160, 44);
    };
    // A node whose widened name runs over another node's box.
    let (hovered, other) = (0..layout.nodes.len())
        .find_map(|h| {
            hover(&mut app, h);
            let e = *app.assets.graph.expanded.first()?;
            (e.rect.x..e.rect.right()).find_map(|x| {
                let hit = app
                    .assets
                    .graph
                    .plane
                    .item_at(&app.assets.graph.index, x, e.rect.y)
                    .map(crate::graph_view::node)?;
                (hit != h).then_some((h, hit))
            })
        })
        .expect("some widened name runs over another node");
    // Select the other node: it is painted last, on top of the widening.
    let key = app.graph().unwrap().nodes()[layout.nodes[other].index]
        .asset_key
        .to_slash();
    let _ = app.go(Target::Asset { key: key.clone() });
    hover(&mut app, hovered);
    assert_eq!(app.assets.graph.hover(), Some(hovered));
    let expanded = app.assets.graph.expanded.clone();
    assert_eq!(expanded.len(), 2, "the widening, then the node over it");
    assert_eq!(expanded[0].id, item(hovered));
    assert_eq!(expanded[1].id, item(other));
    let over = expanded[0].rect.intersection(expanded[1].rect);
    assert!(!over.is_empty());
    let (x, y) = (over.x, over.y);
    // Where the selection shows, the pointer hits the selection.
    assert_eq!(app.assets.graph.node_at(x, y), Some(other));
    let _ = app.on_event(&mouse_with(MouseEventKind::Move, x, y, false, false));
    assert_eq!(app.assets.graph.hover(), Some(other));
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        let _ = app.on_event(&mouse_with(kind, x, y, false, false));
    }
    assert_eq!(
        app.selected_asset().map(AssetKey::to_slash).as_deref(),
        Some(key.as_str()),
        "a click there keeps (activates) the selection"
    );
}

#[test]
fn asking_for_details_shows_a_minimized_or_hidden_detail_pane() {
    use crate::panes::{PaneId, Panes};
    use bmux_tui::event::{MouseButton, MouseEventKind};
    let click = |app: &mut App, (x, y): (u16, u16)| {
        let _ = app.on_event(&mouse_with(
            MouseEventKind::Down(MouseButton::Left),
            x,
            y,
            false,
            false,
        ));
        let _ = app.on_event(&mouse_with(
            MouseEventKind::Up(MouseButton::Left),
            x,
            y,
            false,
            false,
        ));
    };
    // A minimized detail pane (as saved from an earlier session): a second
    // click on the selected node opens it.
    let mut app = graph_app();
    let _ = app.go(Target::Asset {
        key: "gold/revenue".to_owned(),
    });
    app.panes = Panes::new(None);
    let _ = app
        .panes
        .layout
        .get_mut()
        .set_minimized(&PaneId::AssetDetail, true);
    app.assets.graph.detail_open = false;
    app.focus = Focus::List;
    let _ = screen(&mut app, 160, 44);
    assert!(app.panes.layout.borrow().is_minimized(&PaneId::AssetDetail));
    let node = node_cell(&mut app, "gold/revenue");
    click(&mut app, node);
    std::thread::sleep(std::time::Duration::from_millis(600));
    click(&mut app, node);
    let frame = screen(&mut app, 160, 44);
    assert_eq!(app.focus, Focus::Detail);
    assert!(
        !app.panes.layout.borrow().is_minimized(&PaneId::AssetDetail),
        "restored"
    );
    assert!(frame.contains("Overview"), "{frame}");
    // Enter does the same.
    let mut app = graph_app();
    let _ = app.go(Target::Asset {
        key: "gold/revenue".to_owned(),
    });
    app.panes = Panes::new(None);
    let _ = app
        .panes
        .layout
        .get_mut()
        .set_minimized(&PaneId::AssetDetail, true);
    app.assets.graph.detail_open = false;
    app.focus = Focus::List;
    let _ = screen(&mut app, 160, 44);
    let _ = app.on_event(&key(KeyCode::Enter));
    let frame = screen(&mut app, 160, 44);
    assert!(!app.panes.layout.borrow().is_minimized(&PaneId::AssetDetail));
    assert!(frame.contains("Overview"), "{frame}");
    assert_eq!(app.tab, Screen::Assets);
}

#[test]
fn the_detail_pane_lists_an_assets_runs() {
    let mut app = app_with_data("staging");
    let _ = app.go(Target::Asset {
        key: "gold/sales/revenue".to_owned(),
    });
    let _ = screen(&mut app, 160, 44);
    // `n`: the detail's Runs tab.
    let _ = app.on_event(&ch('n'));
    assert_eq!(app.assets.tab, AssetTab::Runs);
    assert_eq!(app.focus, Focus::Detail);
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains("Runs"), "{frame}");
    let asset = app.assets.detail_key.clone().unwrap();
    let runs = app.runs.list.data.clone().unwrap();
    let first = runs[0].run_id.clone();
    let _ = app.on_message(Msg::AssetRuns(asset, Ok(runs)));
    let frame = screen(&mut app, 160, 44);
    assert!(frame.contains(&first[..8]), "{frame}");
    // Enter opens the highlighted run.
    let _ = app.on_event(&key(KeyCode::Enter));
    assert_eq!(app.tab, Screen::Runs);
    assert_eq!(
        app.runs.page.as_ref().map(|p| p.run_id.clone()),
        Some(first)
    );
}

/// The runs of one asset, from a live env:
/// `BDAG_PREVIEW_ENV=<env> BDAG_PREVIEW_ASSET=<key> cargo test -p bdag_app live_asset_runs -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs network access to a Dagster env"]
async fn live_asset_runs() {
    let env = std::env::var("BDAG_PREVIEW_ENV").ok();
    let key = AssetKey::parse(&std::env::var("BDAG_PREVIEW_ASSET").expect("BDAG_PREVIEW_ASSET"));
    let app = App::new(live_launch(env.as_deref()));
    let client = app.client.clone().expect("client");
    let events = client
        .asset_events(
            std::slice::from_ref(&key),
            None,
            None,
            10,
            &["MATERIALIZATION", "FAILED_TO_MATERIALIZE"],
        )
        .await
        .expect("events");
    println!(
        "{} events; run ids {:?}",
        events.len(),
        events
            .iter()
            .take(5)
            .map(|e| e.run_id.clone())
            .collect::<Vec<_>>()
    );
    let detail = client.asset_detail(&key, 10).await.expect("detail");
    println!(
        "detail events {}; run ids {:?}",
        detail.events.len(),
        detail
            .events
            .iter()
            .take(5)
            .map(|e| e.run_id.clone())
            .collect::<Vec<_>>()
    );
    let runs = client
        .asset_runs(&key, &[], &bdag_client::RunsFilter::default(), 50)
        .await
        .expect("runs");
    println!("{} runs", runs.len());
    for run in runs.iter().take(8) {
        println!(
            "{} {:<9} {}",
            &run.run_id[..8],
            run.status.label(),
            run.launched_by()
        );
    }
}

#[tokio::test]
async fn an_open_run_is_listened_to_until_it_is_closed() {
    let mut app = app_with_data("staging");
    let canned = bdag_client::testing::Canned::new();
    app.client = Some(bdag_client::Client::new(std::sync::Arc::new(canned)));
    app.runs.page = None;
    let update = app.open_run_page("r1".to_owned());
    assert_eq!(update.subscriptions.len(), 1);
    app.pay_attention();
    assert!(app.feeds.run.is_some());
    // The same run again, from the start; then closed.
    assert_eq!(app.open_run_page("r1".to_owned()).subscriptions.len(), 1);
    app.runs.page = None;
    app.pay_attention();
    assert!(app.feeds.run.is_none());
}

#[tokio::test]
async fn another_runs_filter_is_another_list_and_the_same_one_is_checked() {
    let mut app = app_with_data("staging");
    let canned = bdag_client::testing::Canned::new();
    app.client = Some(bdag_client::Client::new(std::sync::Arc::new(canned)));
    // The runs and the instance.
    assert_eq!(app.reload_runs().subscriptions.len(), 2);
    assert_eq!(app.reload_runs().subscriptions.len(), 0);
    app.runs.filter.set("failure created:<2h");
    assert_eq!(app.reload_runs().subscriptions.len(), 1);
}
