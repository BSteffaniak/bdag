//! Fixed `kubectl` verbs against an environment's cluster.
//!
//! Only these run: `get pods -o json` (summarized), `logs`, `describe pod`
//! and `get events`. Every call names the env's `--context` (required, so a
//! dev session never reads the prod cluster by accident) and namespace, pod
//! and container names are validated, and output is capped.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use bdag_config_models::EnvProfile;
use serde::Serialize;
use serde_json::Value;

use crate::OpsError;
use crate::text::{head_bytes, tail_bytes};

/// Default timeout of one `kubectl` call.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// Most output bytes kept from one call by default.
pub const DEFAULT_MAX_OUTPUT: usize = 48 * 1024;
/// Most log lines asked for.
pub const MAX_TAIL_LINES: u32 = 2000;
/// Most pods listed.
pub const MAX_PODS: usize = 200;

/// Validate a pod or container name (a DNS-1123 subdomain).
///
/// # Errors
///
/// * [`OpsError::InvalidName`] when `value` is not
///   `^[a-z0-9]([-a-z0-9.]*[a-z0-9])?$` or longer than 253 characters
pub fn validate_name(kind: &'static str, value: &str) -> Result<(), OpsError> {
    let bytes = value.as_bytes();
    let edge = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let ok = !bytes.is_empty()
        && bytes.len() <= 253
        && bytes.first().is_some_and(edge)
        && bytes.last().is_some_and(edge)
        && bytes.iter().all(|b| edge(b) || *b == b'-' || *b == b'.');
    if ok {
        Ok(())
    } else {
        Err(OpsError::InvalidName {
            kind,
            value: value.to_owned(),
        })
    }
}

/// Validate a label selector (`dagster/run-id=abc,app!=x`): letters, digits
/// and `-_./=,!` only.
///
/// # Errors
///
/// * [`OpsError::Refused`] on other characters or an over-long selector
pub fn validate_selector(selector: &str) -> Result<(), OpsError> {
    let ok = !selector.is_empty()
        && selector.len() <= 512
        && selector
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=,!".contains(c));
    if ok {
        Ok(())
    } else {
        Err(OpsError::Refused(format!(
            "label selector `{selector}` may only use letters, digits and -_./=,!"
        )))
    }
}

/// A `kubectl` bound to one environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kube {
    /// The env's name (for messages).
    pub env: String,
    /// `--context`.
    pub context: Option<String>,
    /// `-n`.
    pub namespace: String,
    /// The executable.
    pub kubectl: PathBuf,
    /// Per-call timeout.
    pub timeout: Duration,
    /// Most output bytes kept.
    pub max_output: usize,
}

/// One pod, summarized.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PodSummary {
    /// Name.
    pub name: String,
    /// `Running`, `Pending`, `Failed`…
    pub phase: String,
    /// Ready containers / containers.
    pub ready: String,
    /// Restarts summed over containers.
    pub restarts: u64,
    /// Creation time (RFC 3339).
    pub created: String,
    /// Node.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// `dagster/*` labels (run id, job, step).
    pub dagster_labels: std::collections::BTreeMap<String, String>,
    /// Container problems: waiting reasons (`CrashLoopBackOff`) and last
    /// terminations (`OOMKilled`, exit codes).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

/// Pods listed, with whether more matched than were returned.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PodList {
    /// Pods, newest first.
    pub pods: Vec<PodSummary>,
    /// Pods that matched in all.
    pub total: usize,
    /// More matched than are listed.
    pub truncated: bool,
}

/// Text output of a call.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct KubeText {
    /// The (capped) text.
    pub text: String,
    /// Output was cut.
    pub truncated: bool,
}

impl Kube {
    /// `kubectl` for `env` (named `name`).
    #[must_use]
    pub fn for_env(name: &str, env: &EnvProfile) -> Self {
        Self {
            env: name.to_owned(),
            context: env.kube_context.clone().filter(|c| !c.trim().is_empty()),
            namespace: env.namespace().to_owned(),
            kubectl: PathBuf::from("kubectl"),
            timeout: DEFAULT_TIMEOUT,
            max_output: DEFAULT_MAX_OUTPUT,
        }
    }

    /// The fixed arguments every call starts with.
    ///
    /// # Errors
    ///
    /// * [`OpsError::Config`] when the env has no `kube_context`
    pub fn base_args(&self) -> Result<Vec<String>, OpsError> {
        let context = self.context.as_ref().ok_or_else(|| {
            OpsError::Config(format!(
                "env `{}` has no kube_context; set `kube_context` under [env.{}] in bdag's \
                 config (see `kubectl config get-contexts`)",
                self.env, self.env
            ))
        })?;
        Ok(vec![
            "--context".to_owned(),
            context.clone(),
            "-n".to_owned(),
            self.namespace.clone(),
        ])
    }

    /// Arguments for listing pods.
    ///
    /// # Errors
    ///
    /// * [`Kube::base_args`]' and [`validate_selector`]'s
    pub fn list_pods_args(&self, selector: Option<&str>) -> Result<Vec<String>, OpsError> {
        let mut args = self.base_args()?;
        args.extend(["get", "pods", "-o", "json"].map(str::to_owned));
        if let Some(selector) = selector {
            validate_selector(selector)?;
            args.push("-l".to_owned());
            args.push(selector.to_owned());
        }
        Ok(args)
    }

    /// Arguments for pod logs.
    ///
    /// # Errors
    ///
    /// * [`Kube::base_args`]' and [`validate_name`]'s
    pub fn logs_args(
        &self,
        pod: &str,
        container: Option<&str>,
        tail: u32,
        previous: bool,
    ) -> Result<Vec<String>, OpsError> {
        validate_name("pod", pod)?;
        let mut args = self.base_args()?;
        args.extend(["logs".to_owned(), pod.to_owned()]);
        if let Some(container) = container {
            validate_name("container", container)?;
            args.push("--container".to_owned());
            args.push(container.to_owned());
        }
        args.push("--tail".to_owned());
        args.push(tail.clamp(1, MAX_TAIL_LINES).to_string());
        if previous {
            args.push("--previous".to_owned());
        }
        Ok(args)
    }

    /// Arguments for describing a pod.
    ///
    /// # Errors
    ///
    /// * [`Kube::base_args`]' and [`validate_name`]'s
    pub fn describe_args(&self, pod: &str) -> Result<Vec<String>, OpsError> {
        validate_name("pod", pod)?;
        let mut args = self.base_args()?;
        args.extend(["describe", "pod", pod].map(str::to_owned));
        Ok(args)
    }

    /// Arguments for events.
    ///
    /// # Errors
    ///
    /// * [`Kube::base_args`]' and [`validate_name`]'s
    pub fn events_args(&self, pod: Option<&str>) -> Result<Vec<String>, OpsError> {
        let mut args = self.base_args()?;
        args.extend(["get", "events", "--sort-by=.lastTimestamp"].map(str::to_owned));
        if let Some(pod) = pod {
            validate_name("pod", pod)?;
            args.push("--field-selector".to_owned());
            args.push(format!("involvedObject.name={pod}"));
        }
        Ok(args)
    }

    /// List pods, newest first, optionally by label selector and name
    /// substring.
    ///
    /// # Errors
    ///
    /// * [`OpsError`] from validation or `kubectl`
    pub async fn list_pods(
        &self,
        selector: Option<&str>,
        name_contains: Option<&str>,
        limit: usize,
    ) -> Result<PodList, OpsError> {
        let args = self.list_pods_args(selector)?;
        let output = self.run(&args).await?;
        let value: Value = serde_json::from_str(&output)
            .map_err(|e| OpsError::Kubectl(format!("unexpected output from get pods: {e}")))?;
        Ok(summarize_pods(&value, name_contains, limit.min(MAX_PODS)))
    }

    /// The last `tail` lines of a pod's logs.
    ///
    /// # Errors
    ///
    /// * [`OpsError`] from validation or `kubectl`
    pub async fn pod_logs(
        &self,
        pod: &str,
        container: Option<&str>,
        tail: u32,
        previous: bool,
    ) -> Result<KubeText, OpsError> {
        let args = self.logs_args(pod, container, tail, previous)?;
        let output = self.run(&args).await?;
        let (text, truncated) = tail_bytes(&output, self.max_output);
        Ok(KubeText { text, truncated })
    }

    /// `kubectl describe pod`.
    ///
    /// # Errors
    ///
    /// * [`OpsError`] from validation or `kubectl`
    pub async fn describe_pod(&self, pod: &str) -> Result<KubeText, OpsError> {
        let args = self.describe_args(pod)?;
        let output = self.run(&args).await?;
        let (text, truncated) = head_bytes(&output, self.max_output);
        Ok(KubeText { text, truncated })
    }

    /// Recent events (the newest are last, so the tail is kept).
    ///
    /// # Errors
    ///
    /// * [`OpsError`] from validation or `kubectl`
    pub async fn events(&self, pod: Option<&str>) -> Result<KubeText, OpsError> {
        let args = self.events_args(pod)?;
        let output = self.run(&args).await?;
        let (text, truncated) = tail_bytes(&output, self.max_output);
        Ok(KubeText { text, truncated })
    }

    async fn run(&self, args: &[String]) -> Result<String, OpsError> {
        let mut command = tokio::process::Command::new(&self.kubectl);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let child = command.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                OpsError::KubectlMissing
            } else {
                OpsError::Kubectl(format!("cannot run kubectl: {e}"))
            }
        })?;
        let output = tokio::time::timeout(self.timeout, child.wait_with_output())
            .await
            .map_err(|_| OpsError::Timeout(self.timeout.as_secs()))?
            .map_err(|e| OpsError::Kubectl(e.to_string()))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(kubectl_failure(
                &String::from_utf8_lossy(&output.stderr),
                self.context.as_deref(),
            ))
        }
    }
}

/// A `kubectl` failure with a hint for the common causes.
fn kubectl_failure(stderr: &str, context: Option<&str>) -> OpsError {
    let (stderr, _) = head_bytes(stderr.trim(), 2048);
    let lower = stderr.to_ascii_lowercase();
    let hint = if lower.contains("context") && lower.contains("does not exist") {
        format!(
            " (kube context `{}` is not in your kubeconfig)",
            context.unwrap_or_default()
        )
    } else if lower.contains("unauthorized")
        || lower.contains("forbidden")
        || lower.contains("credentials")
        || lower.contains("token")
        || lower.contains("expired")
    {
        " (not authorized: refresh your cluster credentials, e.g. `aws sso login`)".to_owned()
    } else if lower.contains("unable to connect") || lower.contains("i/o timeout") {
        " (cannot reach the cluster: check your VPN or network)".to_owned()
    } else {
        String::new()
    };
    OpsError::Kubectl(format!("{stderr}{hint}"))
}

/// Summarize `kubectl get pods -o json`.
#[must_use]
pub fn summarize_pods(value: &Value, name_contains: Option<&str>, limit: usize) -> PodList {
    let needle = name_contains.map(str::to_ascii_lowercase);
    let mut pods: Vec<PodSummary> = value["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(summarize_pod)
        .filter(|pod| {
            needle
                .as_deref()
                .is_none_or(|needle| pod.name.to_ascii_lowercase().contains(needle))
        })
        .collect();
    pods.sort_by(|a, b| b.created.cmp(&a.created));
    let total = pods.len();
    pods.truncate(limit);
    PodList {
        truncated: total > pods.len(),
        pods,
        total,
    }
}

fn summarize_pod(item: &Value) -> PodSummary {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let statuses = item["status"]["containerStatuses"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let ready = statuses
        .iter()
        .filter(|s| s["ready"].as_bool() == Some(true))
        .count();
    let mut problems = Vec::new();
    for status in &statuses {
        let name = text(&status["name"]);
        if let Some(reason) = status["state"]["waiting"]["reason"].as_str() {
            problems.push(format!("{name}: waiting ({reason})"));
        }
        if let Some(reason) = status["state"]["terminated"]["reason"].as_str() {
            let code = &status["state"]["terminated"]["exitCode"];
            problems.push(format!("{name}: terminated ({reason}, exit {code})"));
        }
        if let Some(reason) = status["lastState"]["terminated"]["reason"].as_str() {
            let code = &status["lastState"]["terminated"]["exitCode"];
            problems.push(format!("{name}: last terminated ({reason}, exit {code})"));
        }
    }
    let dagster_labels = item["metadata"]["labels"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| key.starts_with("dagster/"))
        .map(|(key, value)| (key.clone(), text(value)))
        .collect();
    PodSummary {
        name: text(&item["metadata"]["name"]),
        phase: text(&item["status"]["phase"]),
        ready: format!("{ready}/{}", statuses.len()),
        restarts: statuses
            .iter()
            .filter_map(|s| s["restartCount"].as_u64())
            .sum(),
        created: text(&item["metadata"]["creationTimestamp"]),
        node: item["spec"]["nodeName"].as_str().map(str::to_owned),
        dagster_labels,
        problems,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kube(context: Option<&str>) -> Kube {
        Kube {
            env: "dev".to_owned(),
            context: context.map(str::to_owned),
            namespace: "dagster".to_owned(),
            kubectl: PathBuf::from("kubectl"),
            timeout: DEFAULT_TIMEOUT,
            max_output: 100,
        }
    }

    #[test]
    fn names_are_validated() {
        for ok in ["a", "dagster-run-abc123-xyz", "pod.name-1", "0abc"] {
            validate_name("pod", ok).unwrap();
        }
        for bad in [
            "",
            "-a",
            "a-",
            "A",
            "a_b",
            "a b",
            "a;rm -rf",
            "--all",
            "a/b",
            &"a".repeat(254),
        ] {
            assert!(validate_name("pod", bad).is_err(), "{bad:?}");
        }
        validate_selector("dagster/run-id=abc,app!=x").unwrap();
        assert!(validate_selector("a=b; rm").is_err());
        assert!(validate_selector("").is_err());
    }

    #[test]
    fn every_call_names_the_context_and_namespace() {
        let k = kube(Some("dev-eks"));
        let args = k.logs_args("pod-1", Some("main"), 99_999, true).unwrap();
        assert_eq!(
            args,
            [
                "--context",
                "dev-eks",
                "-n",
                "dagster",
                "logs",
                "pod-1",
                "--container",
                "main",
                "--tail",
                "2000",
                "--previous"
            ]
        );
        assert_eq!(
            k.events_args(Some("pod-1")).unwrap()[4..],
            [
                "get",
                "events",
                "--sort-by=.lastTimestamp",
                "--field-selector",
                "involvedObject.name=pod-1"
            ]
        );
        assert_eq!(
            k.describe_args("pod-1").unwrap()[4..],
            ["describe", "pod", "pod-1"]
        );
        assert!(k.logs_args("Bad", None, 10, false).is_err());
        let error = kube(None).list_pods_args(None).unwrap_err();
        assert!(error.to_string().contains("kube_context"), "{error}");
    }

    #[test]
    fn pods_are_summarized_newest_first() {
        let value = serde_json::json!({"items": [
            {
                "metadata": {"name": "old-pod", "creationTimestamp": "2026-01-01T00:00:00Z",
                             "labels": {"dagster/run-id": "r1", "app": "x"}},
                "spec": {"nodeName": "n1"},
                "status": {"phase": "Failed", "containerStatuses": [
                    {"name": "main", "ready": false, "restartCount": 2,
                     "state": {"terminated": {"reason": "OOMKilled", "exitCode": 137}},
                     "lastState": {}}
                ]}
            },
            {
                "metadata": {"name": "new-pod", "creationTimestamp": "2026-02-01T00:00:00Z"},
                "status": {"phase": "Running", "containerStatuses": [
                    {"name": "main", "ready": true, "restartCount": 0, "state": {"running": {}}}
                ]}
            }
        ]});
        let list = summarize_pods(&value, None, 10);
        assert_eq!(list.total, 2);
        assert_eq!(list.pods[0].name, "new-pod");
        assert_eq!(list.pods[0].ready, "1/1");
        let old = &list.pods[1];
        assert_eq!(old.restarts, 2);
        assert_eq!(old.dagster_labels.len(), 1);
        assert_eq!(old.problems, ["main: terminated (OOMKilled, exit 137)"]);
        let filtered = summarize_pods(&value, Some("OLD"), 10);
        assert_eq!(filtered.pods.len(), 1);
        let capped = summarize_pods(&value, None, 1);
        assert!(capped.truncated);
    }

    #[test]
    fn failures_carry_hints() {
        let error = kubectl_failure("error: You must be logged in (Unauthorized)", Some("c"));
        assert!(error.to_string().contains("not authorized"), "{error}");
        let error = kubectl_failure("error: context \"c\" does not exist", Some("c"));
        assert!(error.to_string().contains("kubeconfig"), "{error}");
    }

    #[tokio::test]
    async fn a_missing_kubectl_is_reported() {
        let mut k = kube(Some("c"));
        k.kubectl = PathBuf::from("/nonexistent/kubectl-for-bdag-tests");
        let error = k.describe_pod("p").await.unwrap_err();
        assert!(matches!(error, OpsError::KubectlMissing), "{error}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_is_capped_to_the_tail() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("kubectl");
        std::fs::write(
            &fake,
            "#!/bin/sh\ni=0; while [ $i -lt 50 ]; do echo \"line $i\"; i=$((i+1)); done\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut k = kube(Some("c"));
        k.kubectl = fake;
        let logs = k.pod_logs("p", None, 10, false).await.unwrap();
        assert!(logs.truncated);
        assert!(logs.text.len() <= 100);
        assert!(logs.text.ends_with("line 49\n"), "{:?}", logs.text);
    }
}
