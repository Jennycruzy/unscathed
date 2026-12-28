use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status, async_trait};
use virtax_cluster::proof::Vouched;
use virtax_control_api::access as a;
use virtax_program::testing::{Running, loopback};

/// What each begin was told of its browser: the browser named, and what was
/// said of it.
static TOLD: Mutex<Vec<(Option<String>, Option<String>)>> = Mutex::new(Vec::new());

#[derive(Clone)]
struct Control;

#[async_trait]
impl a::access_server::Access for Control {
    async fn begin(
        &self,
        request: Request<a::BeginRequest>,
    ) -> Result<Response<a::BeginAnswer>, Status> {
        let header = |name: &str| {
            request
                .metadata()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        TOLD.lock()
            .expect("told")
            .push((header("virtax-browser"), header("virtax-browser-vouch")));
        Ok(Response::new(a::BeginAnswer {
            attempt: "attempt-1".to_owned(),
            at: "https://provider.virtax.test/authorize".to_owned(),
        }))
    }

    async fn finish(&self, _: Request<a::FinishRequest>) -> Result<Response<a::Session>, Status> {
        Err(Status::unimplemented("not asked here"))
    }
}

async fn signed_in(running: &mut Running, at: SocketAddr, forwarded: Option<&str>) -> String {
    let started = Instant::now();
    let mut stream = loop {
        match TcpStream::connect(at).await {
            Ok(stream) => break stream,
            Err(_) => {
                assert_eq!(
                    running.exited(),
                    None,
                    "the console exited before it listened"
                );
                assert!(
                    started.elapsed() < Duration::from_secs(20),
                    "the console never listened"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };
    let forwarded = forwarded
        .map(|forwarded| format!("X-Forwarded-For: {forwarded}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "POST /console/signIn HTTP/1.1\r\nHost: console\r\n{forwarded}Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .await
        .expect("the console takes it");
    let mut answer = Vec::new();
    stream
        .read_to_end(&mut answer)
        .await
        .expect("the console answers");
    String::from_utf8_lossy(&answer)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// The console names to control the browser a sign-in is begun for, as the
/// ingress node that carried it wrote it last in X-Forwarded-For, with what
/// the console, a node of the cluster, says of it; and names none it cannot
/// tell.
#[tokio::test]
async fn a_sign_in_names_its_browser_with_what_the_console_says_of_it() {
    let host = loopback();
    let listener = TcpListener::bind(SocketAddr::new(host.into(), virtax_client::api::PORT))
        .await
        .expect("the control API's port on the test's own address");
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(a::access_server::AccessServer::new(Control))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    let directory = tempfile::tempdir().expect("a directory");
    let config = directory.path().join("control.toml");
    std::fs::write(
        &config,
        "[common]\ncontrols = []\nranges = []\nkek = \"kek\"\nnode_key = \"node\"\n\n[own]\nname = \"ctl-0\"\nat = \"127.0.0.1\"\n",
    )
    .expect("the configuration is written");
    let key = virtax_cluster::configuration::Configuration::load(&config)
        .expect("the configuration reads")
        .common
        .node_key;
    let vouch = virtax_cluster::proof::Vouch::new(&key);
    let at = SocketAddr::new(host.into(), 7484);
    let mut console = Running::start_alone(
        env!("CARGO_BIN_EXE_virtax-console"),
        &[
            "--listen",
            &at.to_string(),
            "--control",
            &host.to_string(),
            "--config",
            &config.to_string_lossy(),
        ],
    );

    for forwarded in [Some("192.0.2.1, 203.0.113.9"), None, Some("not an address")] {
        let status = signed_in(&mut console, at, forwarded).await;
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    }
    let told = TOLD.lock().expect("told").clone();
    let [(Some(browser), Some(said)), (None, None), (None, None)] = told.as_slice() else {
        panic!("{told:?}");
    };
    assert_eq!(
        browser, "203.0.113.9",
        "the address the ingress node wrote, last"
    );
    let said = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(said)
        .expect("base64");
    let browser: IpAddr = browser.parse().expect("an address");
    assert!(
        vouch.holds(&Vouched::Browser(browser), &said, SystemTime::now()),
        "a vouch a control node believes"
    );
    assert!(!vouch.holds(
        &Vouched::Browser("192.0.2.1".parse().expect("an address")),
        &said,
        SystemTime::now()
    ));
    assert!(console.stop().await.success());
}
