//! The admin API of the real program: how it is switched on, reached and protected.
use http::{Method, StatusCode};
use reqwest::{Client, Response};
use std::{
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};
use tempfile::TempDir;

/// A directory with the database, the secret and the sockets
struct Setup {
    dir: TempDir,
    secret: String,
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Setup {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let secret = format!("{}{}", uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        std::fs::write(dir.path().join("secret"), format!("{secret}\n")).unwrap();
        Self { dir, secret }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The public listener is the socket `public`
    fn command(&self, variables: &[(&str, &str)]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rustical"));
        command
            .arg("serve")
            .env_clear()
            .env("CONFIG_FILE", self.path("none.toml"))
            .env("RUSTICAL_DATA_STORE__SQLITE__DB_URL", self.path("db"))
            .env("RUSTICAL_HTTP__BIND", self.unix("public"))
            .envs(variables.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        command
    }

    fn unix(&self, name: &str) -> String {
        format!("unix:{}", self.path(name).display())
    }

    fn admin(&self, bind: &str) -> Command {
        let secret_file = self.path("secret");
        self.command(&[
            ("RUSTICAL_ADMIN_API__BIND", bind),
            (
                "RUSTICAL_ADMIN_API__SECRET_FILE",
                secret_file.to_str().unwrap(),
            ),
        ])
    }

    async fn start(&self, mut command: Command) -> Server {
        let child = command.stderr(Stdio::null()).spawn().unwrap();
        let mut server = Server(child);
        // Also starts to listen last
        for _ in 0..200 {
            assert!(server.0.try_wait().unwrap().is_none(), "exited");
            if let Ok(response) = socket(&self.path("public"))
                .get("http://localhost/ping")
                .send()
                .await
            {
                assert_eq!(response.status(), StatusCode::OK);
                return server;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("does not listen");
    }

    async fn call(&self, client: &Client, method: Method, url: &str, body: &str) -> Response {
        let request = client.request(method, url).bearer_auth(&self.secret);
        let request = request.header("Content-Type", "application/json");
        request.body(body.to_owned()).send().await.unwrap()
    }

    /// What it writes when it refuses to start
    fn refused(&self, mut command: Command) -> String {
        let mut child = Server(command.stderr(Stdio::piped()).spawn().unwrap());
        for _ in 0..200 {
            if let Some(status) = child.0.try_wait().unwrap() {
                assert!(!status.success());
                let stderr = std::io::read_to_string(child.0.stderr.take().unwrap()).unwrap();
                assert!(!self.path("db").exists(), "touched the data: {stderr}");
                return stderr;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("started");
    }
}

fn socket(path: &Path) -> Client {
    Client::builder().unix_socket(path).build().unwrap()
}

const ACCOUNT: &str = "http://localhost/v1/accounts/ann";

#[tokio::test]
async fn test_unix_socket() {
    let setup = Setup::new();
    let server = setup.start(setup.admin(&setup.unix("admin"))).await;
    let mode = std::fs::metadata(setup.path("admin"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o660);

    let (admin, public) = (socket(&setup.path("admin")), socket(&setup.path("public")));
    assert_eq!(
        admin.get(ACCOUNT).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let created = setup
        .call(&admin, Method::PUT, ACCOUNT, r#"{"enabled": false}"#)
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    // Each listener only has its own routes
    let wrong = setup.call(&public, Method::GET, ACCOUNT, "").await;
    assert_eq!(wrong.status(), StatusCode::NOT_FOUND);
    let wrong = setup
        .call(&admin, Method::GET, "http://localhost/ping", "")
        .await;
    assert_eq!(wrong.status(), StatusCode::NOT_FOUND);
    // After an unread body the connection is not used for what follows
    let large = format!("{{}}{}", " ".repeat(1024 * 1024));
    for _ in 0..3 {
        let request = admin.put(ACCOUNT).body(large.clone()).send().await;
        if let Ok(response) = request {
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        let account = setup.call(&admin, Method::GET, ACCOUNT, "").await;
        assert_eq!(
            account.text().await.unwrap(),
            r#"{"id":"ann","enabled":false}"#
        );
    }

    // Killed, so that the sockets stay behind
    drop(server);
    assert!(setup.path("admin").exists());
    let _server = setup.start(setup.admin(&setup.unix("admin"))).await;
    let account = setup
        .call(&socket(&setup.path("admin")), Method::GET, ACCOUNT, "")
        .await;
    assert_eq!(
        account.text().await.unwrap(),
        r#"{"id":"ann","enabled":false}"#
    );
}

#[tokio::test]
async fn test_tcp() {
    let setup = Setup::new();
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = free.local_addr().unwrap().to_string();
    drop(free);
    let mut server = setup.start(setup.admin(&address)).await;
    let url = format!("http://{address}/v1/accounts/ann");
    let client = Client::new();
    assert_eq!(
        client.get(&url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        setup.call(&client, Method::PUT, &url, "{}").await.status(),
        StatusCode::CREATED
    );

    // Ends when asked to, although a client keeps its connection and another never ends its request
    let mut half = std::net::TcpStream::connect(&address).unwrap();
    half.write_all(b"GET /v1/acc").unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let id = server.0.id().to_string();
    assert!(Command::new("kill").arg(id).status().unwrap().success());
    for _ in 0..200 {
        if let Some(status) = server.0.try_wait().unwrap() {
            assert!(status.success());
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("still running");
}

/// Not even in the messages of the database, which say what they were part of
#[tokio::test]
async fn test_no_names_in_the_log() {
    let setup = Setup::new();
    let mut command = setup.admin(&setup.unix("admin"));
    command.env("RUST_LOG", "debug,sqlx=trace");
    command.stdout(std::fs::File::create(setup.path("log")).unwrap());
    let server = setup.start(command).await;
    let admin = socket(&setup.path("admin"));
    let named = r#"{"displayname": "CANARY", "components": ["VEVENT"]}"#;
    let mut secret = String::new();
    for (method, path, body) in [
        (Method::PUT, "", r#"{"displayname": "CANARY"}"#),
        (Method::PATCH, "", r#"{"displayname": "CANARY"}"#),
        (Method::POST, "/app-tokens", r#"{"name": "CANARY"}"#),
        (Method::PUT, "/collections/calendar/cal", named),
        (
            Method::PATCH,
            "/collections/calendar/cal",
            r#"{"displayname": "CANARY"}"#,
        ),
        (
            Method::PUT,
            "/collections/addressbook/book",
            r#"{"displayname": "CANARY"}"#,
        ),
        (
            Method::PATCH,
            "/collections/addressbook/book",
            r#"{"displayname": "CANARY"}"#,
        ),
        (Method::GET, "/collections", ""),
        (Method::GET, "/app-tokens", ""),
    ] {
        let answer = setup
            .call(&admin, method, &format!("{ACCOUNT}{path}"), body)
            .await;
        assert!(answer.status().is_success(), "{path}");
        let answer = answer.text().await.unwrap();
        if let Some((_, rest)) = answer.split_once(r#""secret":""#) {
            rest.split('"').next().unwrap().clone_into(&mut secret);
        }
    }
    drop(server);
    let log = std::fs::read_to_string(setup.path("log")).unwrap();
    assert!(
        log.contains("insert_principal")
            && log.contains("update_principal")
            && log.contains("INSERT INTO"),
        "{log}"
    );
    assert!(!secret.is_empty());
    for hidden in ["CANARY", &secret, &setup.secret] {
        let line = log.lines().find(|line| line.contains(hidden));
        assert!(line.is_none(), "{}", line.unwrap());
    }
}

/// The command line writes only what it was asked to, however long somebody types the password
#[tokio::test]
async fn test_renamed_while_edited() {
    let setup = Setup::new();
    let _server = setup.start(setup.admin(&setup.unix("admin"))).await;
    let admin = socket(&setup.path("admin"));
    let old = r#"{"displayname": "Old"}"#;
    setup.call(&admin, Method::PUT, ACCOUNT, old).await;
    let mut edit = Command::new(env!("CARGO_BIN_EXE_rustical"))
        .args(["principals", "edit", "ann", "--password"])
        .env_clear()
        .env("CONFIG_FILE", setup.path("none.toml"))
        .env("RUSTICAL_DATA_STORE__SQLITE__DB_URL", setup.path("db"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    // It now waits for the password
    tokio::time::sleep(Duration::from_secs(1)).await;
    let new = r#"{"displayname": "New"}"#;
    let renamed = setup.call(&admin, Method::PATCH, ACCOUNT, new).await;
    assert_eq!(renamed.status(), StatusCode::OK);
    let typed = uuid::Uuid::new_v4().to_string();
    let mut stdin = edit.stdin.take().unwrap();
    stdin.write_all(typed.as_bytes()).unwrap();
    drop(stdin);
    assert!(edit.wait().unwrap().success());
    let account = setup.call(&admin, Method::GET, ACCOUNT, "").await;
    assert_eq!(
        account.text().await.unwrap(),
        r#"{"id":"ann","displayname":"New","enabled":true}"#
    );
}

#[tokio::test]
async fn test_off_by_default() {
    let setup = Setup::new();
    let _server = setup.start(setup.command(&[])).await;
    let mut sockets: Vec<_> = std::fs::read_dir(setup.dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| !name.starts_with("db"))
        .collect();
    sockets.sort();
    assert_eq!(sockets, ["public", "secret"]);
}

#[test]
fn test_refuses_to_start() {
    let setup = Setup::new();
    let admin = setup.unix("admin");
    let short = &setup.secret[..31];
    for (content, reason) in [
        (Some(""), "it is empty"),
        (Some(" \n"), "it is empty"),
        (Some(short), "shorter than 32"),
        (Some(&"a".repeat(40)), "too few different"),
        (Some(&"password".repeat(4)), "repeats itself"),
        (Some(&"correct-horse".repeat(3)[..36]), "repeats itself"),
        (None, "Cannot read"),
    ] {
        let file = setup.path("secret");
        content.map_or_else(
            || std::fs::remove_file(&file).unwrap(),
            |content| std::fs::write(&file, content).unwrap(),
        );
        let stderr = setup.refused(setup.admin(&admin));
        assert!(stderr.contains(reason), "{stderr}");
        assert!(!stderr.contains(short), "{stderr}");
    }

    let setup = Setup::new();
    std::os::unix::fs::symlink(setup.dir.path(), setup.path("link")).unwrap();
    for bind in ["public", "link/public"] {
        let stderr = setup.refused(setup.admin(&setup.unix(bind)));
        assert!(stderr.contains("has to differ"), "{stderr}");
    }
    // Half a configuration is not "off"
    let bind = setup.command(&[("RUSTICAL_ADMIN_API__BIND", &admin)]);
    assert!(setup.refused(bind).contains("secret_file"));
    let secret = setup.path("secret");
    let file = setup.command(&[("RUSTICAL_ADMIN_API__SECRET_FILE", secret.to_str().unwrap())]);
    assert!(setup.refused(file).contains("bind"));
}
