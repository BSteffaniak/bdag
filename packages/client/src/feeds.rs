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

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use futures_util::{FutureExt, Stream, StreamExt, stream};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::models::{
    Backfill, CapturedLogs, InstanceInfo, Instigator, LocationStatus, LogsPage, RunDetail,
    RunEvent, RunStatus, RunSummary,
};
use crate::{Client, ClientError, LiveStream, RunsFilter};

/// A feed. It ends when its [`Attention`] is dropped, or when what it is
/// about can no longer change.
pub type Feed<T> = Pin<Box<dyn Stream<Item = T> + Send>>;

type Result<T> = std::result::Result<T, ClientError>;

/// How often a feed that is pushed checks anyway: a push can be missed.
const DOUBT: Duration = Duration::from_mins(1);
/// How long to collect pushes that come together before looking.
const TOGETHER: Duration = Duration::from_millis(300);
/// The longest wait before trying a dropped connection again.
const RECONNECT: Duration = Duration::from_mins(1);
/// How long after a run finished its last events may still be written.
const LAST_WORDS: Duration = Duration::from_secs(3);
/// Events per page of a run's log.
const PAGE: u32 = 2000;

#[derive(Debug, Clone, Copy)]
struct Wanted {
    looking: bool,
    within: Duration,
    checks: u64,
}

/// How much a consumer cares about a feed right now.
#[derive(Debug)]
pub struct Attention(watch::Sender<Wanted>);

impl Attention {
    /// Someone is looking, and wants to know of changes `within` this long.
    #[must_use]
    pub fn new(within: Duration) -> Self {
        let wanted = Wanted {
            looking: true,
            within,
            checks: 0,
        };
        Self(watch::Sender::new(wanted))
    }

    /// Whether anyone is looking. While nobody is, a feed may stay quiet; it
    /// catches up when someone looks again.
    pub fn set_looking(&self, looking: bool) {
        self.0
            .send_if_modified(|w| std::mem::replace(&mut w.looking, looking) != looking);
    }

    /// How soon changes should be known.
    pub fn set_within(&self, within: Duration) {
        self.0
            .send_if_modified(|w| std::mem::replace(&mut w.within, within) != within);
    }

    /// Check now. The feed answers even if nothing changed.
    pub fn check(&self) {
        self.0.send_modify(|w| w.checks += 1);
    }

    /// Whether anyone is looking (tests).
    #[must_use]
    pub fn is_looking(&self) -> bool {
        self.0.borrow().looking
    }
}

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
            pushes(move || {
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
        let looks = wakes(attention, None);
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
            pushes(move || {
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
        let (client, wanted) = (self.clone(), attention.0.subscribe());
        generate(move |tx| async move {
            // It stops when nobody listens any more, which is no error.
            let _ = RunWatch::new(client, run_id, wanted, tx).run().await;
        })
    }
}

/// Follows one run; every step returns `None` once nobody is listening.
struct RunWatch {
    client: Client,
    run_id: String,
    wanted: watch::Receiver<Wanted>,
    checks: u64,
    tx: mpsc::Sender<RunChange>,
    cursor: Option<String>,
    status: Option<RunStatus>,
    told: Option<std::result::Result<RunDetail, String>>,
}

impl RunWatch {
    fn new(
        client: Client,
        run_id: String,
        mut wanted: watch::Receiver<Wanted>,
        tx: mpsc::Sender<RunChange>,
    ) -> Self {
        let checks = wanted.borrow_and_update().checks;
        Self {
            client,
            run_id,
            wanted,
            checks,
            tx,
            cursor: None,
            status: None,
            told: None,
        }
    }

    async fn run(mut self) -> Option<()> {
        self.look(true).await?;
        if self.status.is_some_and(RunStatus::is_finished) {
            return self.catch_up().await;
        }
        loop {
            if self.status.is_some_and(RunStatus::is_finished) {
                self.catch_up().await?;
                // The run's process has its last word after that.
                tokio::time::sleep(LAST_WORDS).await;
                return self.catch_up().await;
            }
            self.listen().await?;
            let asked = self.wait().await?;
            self.look(asked).await?;
        }
    }

    /// Take events as they are pushed, until that ends or is not possible.
    async fn listen(&mut self) -> Option<()> {
        self.catch_up().await?;
        let cursor = self.cursor.clone();
        let live = self.client.run_logs_live(&self.run_id, cursor.as_deref());
        let Ok(mut live) = live.await else {
            return Some(());
        };
        let mut look_at: Option<Instant> = None;
        let mut doubt = Instant::now() + DOUBT;
        loop {
            let look = look_at.map_or(doubt, |at| at.min(doubt));
            tokio::select! {
                pushed = live.next() => {
                    let Some(Ok(page)) = pushed else {
                        return Some(());
                    };
                    if !page.cursor.is_empty() {
                        self.cursor = Some(page.cursor.clone());
                    }
                    if page.events.iter().any(changes_run) {
                        look_at.get_or_insert_with(|| Instant::now() + TOGETHER);
                    }
                    if !page.events.is_empty() {
                        self.tx.send(RunChange::Events(Ok(page))).await.ok()?;
                    }
                }
                () = tokio::time::sleep_until(look) => {
                    self.look(false).await?;
                    look_at = None;
                    doubt = Instant::now() + DOUBT;
                }
                changed = self.wanted.changed() => {
                    changed.ok()?;
                    if self.asked() {
                        self.look(true).await?;
                    }
                }
            }
            if self.status.is_some_and(RunStatus::is_finished) {
                return Some(());
            }
        }
    }

    /// Whether a check was asked for since the last time.
    fn asked(&mut self) -> bool {
        let checks = self.wanted.borrow_and_update().checks;
        std::mem::replace(&mut self.checks, checks) != checks
    }

    /// Wait until it is time to look again. Whether that was asked for.
    async fn wait(&mut self) -> Option<bool> {
        if self.status.is_some_and(RunStatus::is_finished) {
            return Some(false);
        }
        let start = Instant::now();
        loop {
            if self.asked() {
                return Some(true);
            }
            let now = *self.wanted.borrow();
            tokio::select! {
                changed = self.wanted.changed() => changed.ok()?,
                () = tokio::time::sleep_until(start + now.within), if now.looking => {
                    return Some(false);
                }
            }
        }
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

/// A stream of what `run` sends, running it as the stream is read.
fn generate<T, F>(run: impl FnOnce(mpsc::Sender<T>) -> F) -> Feed<T>
where
    T: Send + 'static,
    F: Future<Output = ()> + Send + 'static,
{
    let (tx, rx) = mpsc::channel(16);
    let work = stream::once(run(tx)).filter_map(|()| std::future::ready(None));
    let sent = stream::unfold(rx, |mut rx| async move {
        let item = rx.recv().await?;
        Some((item, rx))
    });
    Box::pin(stream::select(sent, work))
}

/// What a push connection says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Push {
    /// It works from now on.
    Open,
    /// Something changed.
    News,
    /// It dropped, or could not be made.
    Lost,
}

/// Listen to what `open` connects to, connecting again whenever it drops.
fn pushes<T, F>(open: impl Fn() -> F + Send + 'static) -> Feed<Push>
where
    T: Send + 'static,
    F: Future<Output = Result<LiveStream<T>>> + Send + 'static,
{
    generate(move |tx| async move {
        let mut pause = Duration::from_secs(1);
        loop {
            if let Ok(mut live) = open().await {
                if tx.send(Push::Open).await.is_err() {
                    return;
                }
                while let Some(Ok(_)) = live.next().await {
                    pause = Duration::from_secs(1);
                    if tx.send(Push::News).await.is_err() {
                        return;
                    }
                }
            }
            if tx.send(Push::Lost).await.is_err() {
                return;
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(RECONNECT);
        }
    })
}

/// Why a feed looks for changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wake {
    /// It was asked to, or has never looked: it owes an answer.
    Asked,
    /// It is time, or something was pushed.
    Due,
}

struct Wakes {
    wanted: watch::Receiver<Wanted>,
    checks: u64,
    pushes: Option<Feed<Push>>,
    first: bool,
    /// Whether pushes are arriving, so that asking is only a precaution.
    pushed: bool,
    /// Something changed while nobody was looking.
    stale: bool,
}

impl Wakes {
    async fn next(&mut self) -> Option<Wake> {
        if std::mem::replace(&mut self.first, false) {
            return Some(Wake::Asked);
        }
        let start = Instant::now();
        loop {
            let now = *self.wanted.borrow_and_update();
            if std::mem::replace(&mut self.checks, now.checks) != now.checks {
                return Some(Wake::Asked);
            }
            if now.looking && std::mem::replace(&mut self.stale, false) {
                return Some(Wake::Due);
            }
            let within = if self.pushed {
                now.within.max(DOUBT)
            } else {
                now.within
            };
            tokio::select! {
                changed = self.wanted.changed() => changed.ok()?,
                () = tokio::time::sleep_until(start + within), if now.looking => {
                    return Some(Wake::Due);
                }
                push = next_push(&mut self.pushes) => self.take(push).await,
            }
        }
    }

    async fn take(&mut self, push: Push) {
        match push {
            Push::Open | Push::News => {
                self.pushed = true;
                // Connecting again, something may have been missed.
                self.stale = true;
                tokio::time::sleep(TOGETHER).await;
                while let Some(push) = next_push(&mut self.pushes).now_or_never() {
                    self.pushed = push != Push::Lost;
                }
            }
            Push::Lost => self.pushed = false,
        }
    }
}

/// The next push; never, without any.
async fn next_push(pushes: &mut Option<Feed<Push>>) -> Push {
    if let Some(feed) = pushes {
        if let Some(push) = feed.next().await {
            return push;
        }
        *pushes = None;
    }
    std::future::pending().await
}

/// When to look: at once, whenever asked or pushed, and as often as the
/// consumer wants while it is looking. The time runs from the end of the
/// last look.
fn wakes(
    attention: &Attention,
    pushes: Option<Feed<Push>>,
) -> impl Stream<Item = Wake> + Send + use<> {
    let mut wanted = attention.0.subscribe();
    let checks = wanted.borrow_and_update().checks;
    let wakes = Wakes {
        wanted,
        checks,
        pushes,
        first: true,
        pushed: false,
        stale: false,
    };
    stream::unfold(wakes, |mut wakes| async move {
        let wake = wakes.next().await?;
        Some((wake, wakes))
    })
}

/// A feed of something that is fetched whole: what it is now, then what it
/// becomes. An error is reported once until it changes.
fn snapshots<T, F>(
    attention: &Attention,
    pushes: Option<Feed<Push>>,
    mut fetch: impl FnMut() -> F + Send + 'static,
) -> Feed<Result<T>>
where
    T: Clone + PartialEq + Send + 'static,
    F: Future<Output = Result<T>> + Send + 'static,
{
    let mut last: Option<std::result::Result<T, String>> = None;
    let looks = wakes(attention, pushes).then(move |wake| {
        let fetched = fetch();
        async move { (wake, fetched.await) }
    });
    Box::pin(looks.filter_map(move |(wake, found)| {
        let new = found.clone().map_err(|e| e.to_string());
        let news = wake == Wake::Asked || last.as_ref() != Some(&new);
        last = Some(new);
        std::future::ready(news.then_some(found))
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use serde_json::json;

    use super::*;
    use crate::testing::Canned;

    const MINUTE: Duration = Duration::from_mins(1);

    /// A feed that counts how often it was asked, answering with `of(n)`.
    fn counted(
        attention: &Attention,
        pushes: Option<Feed<Push>>,
        of: fn(u32) -> u32,
    ) -> (Feed<Result<u32>>, Arc<AtomicU32>) {
        let count = Arc::new(AtomicU32::new(0));
        let shared = Arc::clone(&count);
        let feed = snapshots(attention, pushes, move || {
            let n = shared.fetch_add(1, Ordering::SeqCst) + 1;
            async move { Ok(of(n)) }
        });
        (feed, count)
    }

    async fn within<T>(feed: &mut Feed<T>, time: Duration) -> Option<T> {
        tokio::time::timeout(time, feed.next()).await.ok().flatten()
    }

    #[tokio::test(start_paused = true)]
    async fn asking_again_is_told_only_when_something_changed() {
        let attention = Attention::new(MINUTE);
        let (mut feed, count) = counted(&attention, None, |n| n / 4);
        assert_eq!(within(&mut feed, MINUTE).await.unwrap().unwrap(), 0);
        assert!(within(&mut feed, MINUTE * 5 / 2).await.is_none());
        assert_eq!(within(&mut feed, MINUTE).await.unwrap().unwrap(), 1);
        assert_eq!(count.load(Ordering::SeqCst), 4);
        // Asked, it answers even with nothing new.
        attention.check();
        let answer = within(&mut feed, Duration::from_millis(1)).await;
        assert_eq!(answer.unwrap().unwrap(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn nobody_looking_means_no_requests_until_someone_does() {
        let attention = Attention::new(MINUTE);
        let (mut feed, count) = counted(&attention, None, |n| n);
        within(&mut feed, MINUTE).await.unwrap().unwrap();
        attention.set_looking(false);
        assert!(within(&mut feed, MINUTE * 60).await.is_none());
        assert_eq!(count.load(Ordering::SeqCst), 1);
        attention.set_looking(true);
        assert_eq!(within(&mut feed, MINUTE).await.unwrap().unwrap(), 2);
        drop(attention);
        let ended = tokio::time::timeout(MINUTE, feed.next()).await;
        assert!(matches!(ended, Ok(None)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_push_is_heard_at_once_and_replaces_asking() {
        let attention = Attention::new(Duration::from_secs(5));
        let (tx, rx) = mpsc::channel(8);
        let pushes: Feed<Push> = Box::pin(stream::unfold(rx, |mut rx| async move {
            let push = rx.recv().await?;
            Some((push, rx))
        }));
        let (mut feed, count) = counted(&attention, Some(pushes), |n| n);
        within(&mut feed, MINUTE).await.unwrap().unwrap();
        tx.send(Push::Open).await.unwrap();
        within(&mut feed, Duration::from_secs(1))
            .await
            .unwrap()
            .unwrap();
        // While pushes work, five seconds pass without a request.
        assert!(within(&mut feed, Duration::from_secs(50)).await.is_none());
        // Several at once are one look.
        for _ in 0..5 {
            tx.send(Push::News).await.unwrap();
        }
        within(&mut feed, Duration::from_secs(1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 3);
        // Without them, it asks as often as it would have.
        tx.send(Push::Lost).await.unwrap();
        assert!(within(&mut feed, Duration::from_secs(6)).await.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_push_nobody_saw_is_looked_into_when_someone_looks() {
        let attention = Attention::new(MINUTE * 60);
        let pushes: Feed<Push> =
            Box::pin(stream::iter([Push::Open, Push::News]).chain(stream::pending()));
        attention.set_looking(false);
        let (mut feed, count) = counted(&attention, Some(pushes), |n| n);
        within(&mut feed, MINUTE).await.unwrap().unwrap();
        assert!(within(&mut feed, MINUTE).await.is_none());
        attention.set_looking(true);
        assert!(within(&mut feed, Duration::from_secs(1)).await.is_some());
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_connection_is_made_again() {
        let tries = Arc::new(AtomicU32::new(0));
        let shared = Arc::clone(&tries);
        let mut feed = pushes(move || {
            let n = shared.fetch_add(1, Ordering::SeqCst);
            async move {
                if n == 0 {
                    return Err(ClientError::Network("refused".to_owned()));
                }
                let (tx, receiver) = mpsc::channel(1);
                tx.send(Ok(serde_json::Value::Null)).await.unwrap();
                Ok(LiveStream {
                    receiver,
                    decode: |_| Ok(()),
                })
            }
        });
        let mut heard = Vec::new();
        for _ in 0..5 {
            heard.push(within(&mut feed, MINUTE).await.unwrap());
        }
        let (open, news, lost) = (Push::Open, Push::News, Push::Lost);
        assert_eq!(heard, [lost, open, news, lost, open]);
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
