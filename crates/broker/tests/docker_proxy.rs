//! What the attempt tests on the supported host assume about their Docker proxy. If it did
//! not withhold or count correctly, those tests would prove nothing.

#[path = "common/docker_proxy.rs"]
mod docker_proxy;

use bollard::Docker;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{CreateContainerOptions, RemoveContainerOptions};
use docker_proxy::{Action, CREATE, DockerProxy, REMOVE, START};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;
use tokio::time::{sleep, timeout};
use uuid::Uuid;

const IMAGE: &str =
    "postgres@sha256:5a7b763f3942d5a6fb42d1d966db8b86de69dfb6ebe7a95670231bc110622a9d";

struct Ctx {
    name: String,
    directory: PathBuf,
    proxy: DockerProxy,
    /// Through the proxy.
    client: Docker,
}

impl Drop for Ctx {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "--force", "--volumes", &self.name])
            .output();
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

impl Ctx {
    fn new() -> Self {
        let name = format!("neoraptor-test-{}", Uuid::now_v7());
        let directory = std::env::temp_dir().join(&name);
        std::fs::create_dir(&directory).expect("a directory");
        let proxy = DockerProxy::start(&directory.join("proxy.sock"));
        let client = Docker::connect_with_unix(proxy.socket(), 60, bollard::API_DEFAULT_VERSION)
            .expect("connect to Docker");
        Self {
            name,
            directory,
            proxy,
            client,
        }
    }

    /// The warnings of Docker's answer.
    async fn create(&self) -> Vec<String> {
        let options = CreateContainerOptions {
            name: Some(self.name.clone()),
            ..CreateContainerOptions::default()
        };
        let body = ContainerCreateBody {
            image: Some(IMAGE.to_owned()),
            cmd: Some(vec!["true".to_owned()]),
            ..ContainerCreateBody::default()
        };
        let created = self.client.create_container(Some(options), body).await;
        created.expect("create").warnings
    }

    fn exists(&self) -> bool {
        let found = Command::new("docker")
            .args(["container", "inspect", &self.name])
            .output();
        found.expect("docker is installed").status.success()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_request_reaches_docker_only_after_its_release() {
    let ctx = Ctx::new();
    ctx.proxy.on(CREATE, Action::HoldRequest);
    let (warnings, ()) = tokio::join!(ctx.create(), async {
        ctx.proxy.until_held(CREATE).await;
        sleep(Duration::from_millis(300)).await;
        assert_eq!(
            (ctx.proxy.sent(CREATE), ctx.proxy.delivered(CREATE)),
            (1, 0)
        );
        assert!(!ctx.exists());
        ctx.proxy.forward_all();
    });
    assert_eq!(warnings, Vec::<String>::new());
    assert!(ctx.exists());
    assert_eq!(ctx.proxy.delivered(CREATE), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_request_of_a_gone_client_never_reaches_docker() {
    let ctx = Ctx::new();
    ctx.proxy.on(CREATE, Action::HoldRequest);
    let gave_up = timeout(Duration::from_secs(1), ctx.create()).await;
    assert!(gave_up.is_err());
    while ctx.proxy.holds(CREATE) {
        sleep(Duration::from_millis(10)).await;
    }
    ctx.proxy.forward_all();
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        (ctx.proxy.sent(CREATE), ctx.proxy.delivered(CREATE)),
        (1, 0)
    );
    assert!(!ctx.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_answer_hides_what_docker_has_done() {
    let ctx = Ctx::new();
    ctx.proxy.on(CREATE, Action::HoldAnswer);
    let gave_up = timeout(Duration::from_secs(5), ctx.create()).await;
    assert!(gave_up.is_err());
    assert!(ctx.exists());
    assert_eq!(ctx.proxy.delivered(CREATE), 1);

    ctx.proxy.forward_all();
    ctx.proxy.on(START, Action::HoldAnswer);
    let start = ctx.client.start_container(&ctx.name, None);
    let (started, ()) = tokio::join!(start, async {
        ctx.proxy.until_held(START).await;
        ctx.proxy.forward_all();
    });
    started.expect("the answer arrives after its release");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_answer_contains_a_warning() {
    let ctx = Ctx::new();
    ctx.proxy.on(CREATE, Action::AddWarning);
    assert_eq!(ctx.create().await, ["from the test"]);
    let options = RemoveContainerOptions {
        v: true,
        ..RemoveContainerOptions::default()
    };
    let removed = ctx.client.remove_container(&ctx.name, Some(options)).await;
    removed.expect("remove");
    assert_eq!(ctx.proxy.delivered(REMOVE), 1);
}
