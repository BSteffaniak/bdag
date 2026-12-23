//! Feeds: things that change, as streams of their changes.
//!
//! A consumer subscribes to what it shows and hears about it when it
//! changes. How a feed finds out is this module's business alone. Dagster
//! pushes three things (a run's events, captured output, code locations), so
//! those feeds listen, reconnect when the connection drops, and check now
//! and then in case something was missed. The rest it can only be asked
//! about, again and again. When Dagster starts pushing one of those, or a
//! server cannot push at all, only what is in here changes.
//!
//! A consumer does have a say in how much a feed matters to it, through an
//! [`Attention`]: whether anyone is looking, how fresh is fresh enough, and
//! "check now".

use std::time::Duration;

pub use bmux_feeds::{Attention, Feed};
use bmux_feeds::{Wake, Wakes, generate, reconnecting, snapshots};
use futures_util::StreamExt as _;
use tokio::sync::mpsc;

use crate::models::{
    Backfill, CapturedLogs, InstanceInfo, Instigator, LocationStatus, LogsPage, RunDetail,
    RunEvent, RunStatus, RunSummary,
};
use crate::{Client, ClientError, RunsFilter};

type Result<T> = std::result::Result<T, ClientError>;

/// How long after a run finished its last events may still be written.
const LAST_WORDS: Duration = Duration::from_secs(3);
/// Events per page of a run's log.
const PAGE: u32 = 2000;

/// What happened to a run.
#[derive(Debug)]
pub enum RunChange {
    /// Its status or steps, as they are now.
    Detail(Box<Result<RunDetail>>),
    /// More of its events, following the ones before; `has_more` when the
    /// next ones are already on their way.
    Events(Result<LogsPage>),
}

impl Client {
    /// The code locations.
    pub fn locations_feed(&self, attention: &Attention) -> Feed<Result<Vec<LocationStatus>>> {
        let (client, listening) = (self.clone(), self.clone());
        let pushes = self.has_live().then(|| {
            reconnecting(move || {
                let client = listening.clone();
                async move { client.locations_live().await }
            })
        });
        snapshots(attention, pushes, move || {
            let client = client.clone();
            async move { client.locations().await }
        })
    }

    /// The newest `limit` runs that pass `filter`, which is asked for each
    /// time (its times may be relative to now).
    pub fn runs_feed(
        &self,
        filter: impl Fn() -> RunsFilter + Send + 'static,
        limit: u32,
        attention: &Attention,
    ) -> Feed<Result<Vec<RunSummary>>> {
        let client = self.clone();
        snapshots(attention, None, move || {
            let (client, filter) = (client.clone(), filter());
            async move { client.runs(&filter, None, limit).await }
        })
    }

    /// The instance: daemons, the run queue, concurrency pools.
    pub fn instance_feed(&self, attention: &Attention) -> Feed<Result<InstanceInfo>> {
        let client = self.clone();
        snapshots(attention, None, move || {
            let client = client.clone();
            async move { client.instance().await }
        })
    }

    /// Sensors and schedules with their last `ticks` ticks.
    pub fn instigators_feed(
        &self,
        ticks: u32,
        attention: &Attention,
    ) -> Feed<Result<Vec<Instigator>>> {
        let client = self.clone();
        snapshots(attention, None, move || {
            let client = client.clone();
            async move { client.instigators(ticks).await }
        })
    }

    /// The newest `limit` backfills.
    pub fn backfills_feed(&self, limit: u32, attention: &Attention) -> Feed<Result<Vec<Backfill>>> {
        let client = self.clone();
        snapshots(attention, None, move || {
            let client = client.clone();
            async move { client.backfills(None, limit).await }
        })
    }

    /// Says when assets may have changed (materialized, gone stale): there
    /// are too many to follow each, so the consumer asks about the ones it
    /// shows.
    pub fn assets_feed(&self, attention: &Attention) -> Feed<()> {
        let looks = Wakes::new(attention, None).into_stream();
        Box::pin(looks.filter_map(|wake| std::future::ready((wake == Wake::Due).then_some(()))))
    }

    /// A step's captured output, as it grows.
    pub fn output_feed(
        &self,
        run_id: String,
        file_key: String,
        attention: &Attention,
    ) -> Feed<Result<CapturedLogs>> {
        let client = self.clone();
        let (listening, key) = (self.clone(), (run_id.clone(), file_key.clone()));
        let pushes = self.has_live().then(|| {
            reconnecting(move || {
                let (client, key) = (listening.clone(), key.clone());
                async move { client.captured_logs_live(&key.0, &key.1).await }
            })
        });
        snapshots(attention, pushes, move || {
            let (client, run, file) = (client.clone(), run_id.clone(), file_key.clone());
            async move { client.captured_logs(&run, &file).await }
        })
    }

    /// Everything that happens to a run, from its first event until it has
    /// finished.
    pub fn run_feed(&self, run_id: String, attention: &Attention) -> Feed<RunChange> {
        let client = self.clone();
        let wakes = Wakes::new(attention, None);
        generate(move |out| async move {
            let (tx, mut rx) = mpsc::channel(16);
            let watch = RunWatch::new(client, run_id, wakes, tx).run();
            let pass_on = async {
                while let Some(change) = rx.recv().await {
                    if out.send(change).await.is_err() {
                        return;
                    }
                }
            };
            // It stops when nobody listens any more, which is no error.
            let _ = tokio::join!(watch, pass_on);
        })
    }
}

/// Follows one run; every step returns `None` once nobody is listening.
struct RunWatch {
    client: Client,
    run_id: String,
    wakes: Wakes,
    tx: mpsc::Sender<RunChange>,
    cursor: Option<String>,
    status: Option<RunStatus>,
    told: Option<std::result::Result<RunDetail, String>>,
}

impl RunWatch {
    const fn new(
        client: Client,
        run_id: String,
        wakes: Wakes,
        tx: mpsc::Sender<RunChange>,
    ) -> Self {
        Self {
            client,
            run_id,
            wakes,
            tx,
            cursor: None,
            status: None,
            told: None,
        }
    }

    async fn run(mut self) -> Option<()> {
        self.look(true).await?;
        if self.is_over() {
            return self.catch_up().await;
        }
        loop {
            self.catch_up().await?;
            self.listen().await?;
            if !self.is_over() {
                // Not pushed (any more): look again when it is time.
                self.wakes.set_pushed(false);
                let wake = self.wakes.next().await?;
                self.look(wake == Wake::Asked).await?;
            }
            if self.is_over() {
                // Events written up to the end may come after the status, and
                // the last word of the run's process after that.
                self.catch_up().await?;
                tokio::time::sleep(LAST_WORDS).await;
                return self.catch_up().await;
            }
        }
    }

    fn is_over(&self) -> bool {
        self.status.is_some_and(RunStatus::is_finished)
    }

    /// Take events as they are pushed, until that ends or is not possible, or
    /// the run is over.
    async fn listen(&mut self) -> Option<()> {
        let cursor = self.cursor.clone();
        let live = self.client.run_logs_live(&self.run_id, cursor.as_deref());
        let Ok(mut live) = live.await else {
            return Some(());
        };
        self.wakes.set_pushed(true);
        while !self.is_over() {
            tokio::select! {
                pushed = live.next() => {
                    let Some(Ok(page)) = pushed else {
                        return Some(());
                    };
                    if !page.cursor.is_empty() {
                        self.cursor = Some(page.cursor.clone());
                    }
                    if page.events.iter().any(changes_run) {
                        self.wakes.news();
                    }
                    if !page.events.is_empty() {
                        self.tx.send(RunChange::Events(Ok(page))).await.ok()?;
                    }
                }
                wake = self.wakes.next() => self.look(wake? == Wake::Asked).await?,
            }
        }
        Some(())
    }

    /// Send the events written since the last ones, page by page.
    async fn catch_up(&mut self) -> Option<()> {
        loop {
            let cursor = self.cursor.clone();
            let page = self
                .client
                .run_logs(&self.run_id, cursor.as_deref(), PAGE)
                .await;
            let (more, news) = match &page {
                Ok(page) => {
                    self.cursor = Some(page.cursor.clone());
                    // The first page says there is nothing yet, too.
                    let news = !page.events.is_empty() || cursor.is_none();
                    (page.has_more, news)
                }
                Err(_) => (false, true),
            };
            if news {
                self.tx.send(RunChange::Events(page)).await.ok()?;
            }
            if !more {
                return Some(());
            }
        }
    }

    /// See how the run is doing, and say so if that is news or was asked.
    async fn look(&mut self, asked: bool) -> Option<()> {
        let detail = self.client.run_detail(&self.run_id).await;
        if let Ok(detail) = &detail {
            self.status = Some(detail.summary.status);
        }
        let told = detail.clone().map_err(|e| e.to_string());
        if asked || self.told.as_ref() != Some(&told) {
            self.told = Some(told);
            let change = RunChange::Detail(Box::new(detail));
            self.tx.send(change).await.ok()?;
        }
        self.wakes.looked();
        Some(())
    }
}

/// Whether an event can mean that the run's status or steps changed.
fn changes_run(event: &RunEvent) -> bool {
    let kind = event.event_type.as_deref().unwrap_or_default();
    ["RUN_", "PIPELINE_", "STEP_"]
        .iter()
        .any(|prefix| kind.starts_with(prefix))
        || event.typename.starts_with("Run")
        || event.typename.starts_with("ExecutionStep")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::testing::Canned;

    const MINUTE: Duration = Duration::from_mins(1);

    async fn within<T>(feed: &mut Feed<T>, time: Duration) -> Option<T> {
        tokio::time::timeout(time, feed.next()).await.ok().flatten()
    }

    fn run_json(status: &str) -> serde_json::Value {
        json!({ "runOrError": {
            "__typename": "Run",
            "runId": "r1", "jobName": "orders", "status": status,
            "creationTime": 1.0, "tags": [], "stepStats": [],
        }})
    }

    fn events_json(messages: &[&str]) -> serde_json::Value {
        let events: Vec<_> = messages
            .iter()
            .map(|m| json!({ "__typename": "LogMessageEvent", "message": m, "timestamp": "1" }))
            .collect();
        json!({ "logsForRun": {
            "__typename": "EventConnection",
            "events": events, "cursor": "c", "hasMore": false,
        }})
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_is_followed_until_it_has_finished() {
        let canned = Canned::new()
            .with("Run", run_json("STARTED"))
            .with("RunLogs", events_json(&["one"]));
        let client = Client::new(Arc::new(canned.clone()));
        let attention = Attention::new(Duration::from_secs(2));
        let mut feed = client.run_feed("r1".to_owned(), &attention);
        let status = |change: Option<RunChange>| match change {
            Some(RunChange::Detail(detail)) => detail.unwrap().summary.status,
            other => panic!("{other:?}"),
        };
        let events = |change: Option<RunChange>| match change {
            Some(RunChange::Events(page)) => page.unwrap().events.len(),
            other => panic!("{other:?}"),
        };
        assert_eq!(status(within(&mut feed, MINUTE).await), RunStatus::Started);
        assert_eq!(events(within(&mut feed, MINUTE).await), 1);
        // Nothing new: it keeps looking, and says nothing.
        canned.set("RunLogs", Ok(events_json(&[])));
        assert!(within(&mut feed, MINUTE).await.is_none());
        canned.set("Run", Ok(run_json("SUCCESS")));
        assert_eq!(status(within(&mut feed, MINUTE).await), RunStatus::Success);
        // An event written after that is not lost.
        assert!(within(&mut feed, Duration::from_secs(1)).await.is_none());
        canned.set("RunLogs", Ok(events_json(&["process exited"])));
        assert_eq!(events(within(&mut feed, MINUTE).await), 1);
        let ended = tokio::time::timeout(MINUTE, feed.next()).await;
        assert!(matches!(ended, Ok(None)), "nothing can change any more");
    }
}
