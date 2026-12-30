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
            .stdout(Stdio::null())
            .stderr(Stdio::null());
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
        let child = command.spawn().unwrap();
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

/// What people are called, write or type, also if it is wrong. The levels are the default and one
/// for looking for errors
#[tokio::test]
async fn test_nothing_of_people_in_the_log() {
    for level in [None, Some("trace")] {
        let setup = Setup::new();
        let logged = || {
            let mut command = setup.admin(&setup.unix("admin"));
            command.env("NO_COLOR", "1");
            command.envs(level.map(|level| ("RUST_LOG", level)));
            let mut log = std::fs::File::options();
            let log = log.create(true).append(true).open(setup.path("log"));
            let log = log.unwrap();
            command.stdout(log.try_clone().unwrap()).stderr(log);
            command
        };
        let server = setup.start(logged()).await;
        let secret = people_and_their_errors(&setup).await;
        drop(server);

        // Objects that are broken in the database
        let db = format!("sqlite://{}", setup.path("db").display());
        let db = sqlx::SqlitePool::connect(&db).await.unwrap();
        for broken in [
            "UPDATE calendarobjects SET ics = replace(ics, 'DTSTART:20260101', 'DTSTART:Canary')",
            "UPDATE addressobjects SET vcf = replace(vcf, 'TEL:', '')",
        ] {
            let changed = sqlx::query(broken).execute(&db).await.unwrap();
            assert_eq!(changed.rows_affected(), 1);
        }
        db.close().await;
        let server = setup.start(logged()).await;
        let public = socket(&setup.path("public"));
        for object in [
            "caldav/principal/1001/cal/a.ics",
            "carddav/principal/1001/book/a.vcf",
        ] {
            let object = public.get(format!("http://localhost/{object}"));
            let answer = object.basic_auth("1001", Some(&secret)).send().await;
            assert_eq!(answer.unwrap().status(), StatusCode::INTERNAL_SERVER_ERROR);
        }
        drop(server);

        let log = std::fs::read_to_string(setup.path("log")).unwrap();
        for part in [
            // Otherwise this would prove nothing
            "put_event{",
            "id: \"1001\"",
            "client error",
            "invalid calendar data: invalid date or time",
            "invalid calendar data: invalid recurrence rule",
            "Failed password login attempt account=\"1001\"",
            "Invalid calendar object found at 1001/cal/a.ics. Error: invalid date or time",
            "Invalid address object found at 1001/book/a.vcf. Error: content line error",
            "Panic: Invalid calendar timezone id",
            "it may hold content",
        ] {
            assert!(log.contains(part), "no {part}: {log}");
        }
        for line in log.lines() {
            let hidden = line.to_lowercase().contains("canary") || line.contains(&secret);
            assert!(!hidden, "{line}");
        }
    }
}

/// Also if `RUST_LOG` only asks for something else
#[tokio::test]
async fn test_panics_are_never_silent() {
    let setup = Setup::new();
    let mut command = setup.admin(&setup.unix("admin"));
    let log = std::fs::File::create(setup.path("log")).unwrap();
    command
        .env("RUST_LOG", "rustical_carddav=debug")
        .stderr(log);
    let _server = setup.start(command).await;
    let admin = socket(&setup.path("admin"));
    setup.call(&admin, Method::PUT, ACCOUNT, "{}").await;
    let url = format!("{ACCOUNT}/app-tokens");
    let token = setup.call(&admin, Method::POST, &url, r#"{"name": "x"}"#);
    let token = token.await.text().await.unwrap();
    let (_, secret) = token.split_once(r#""secret":""#).unwrap();
    let answer = socket(&setup.path("public"))
        .request(
            Method::from_bytes(b"IMPORT").unwrap(),
            "http://localhost/caldav/principal/ann/cal",
        )
        .basic_auth("ann", secret.split('"').next())
        .body("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\nX-WR-TIMEZONE:x\r\nEND:VCALENDAR\r\n")
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let log = std::fs::read_to_string(setup.path("log")).unwrap();
    assert!(log.contains("Panic: Invalid calendar timezone id"), "{log}");
}

/// What usually goes wrong for two people. Every text of them has the word canary. Returns the
/// app token of the first
async fn people_and_their_errors(setup: &Setup) -> String {
    let (admin, public) = (socket(&setup.path("admin")), socket(&setup.path("public")));
    let mut secrets = vec![];
    for (id, name) in [("1001", "ann"), ("1002", "ben")] {
        let account = format!("http://localhost/v1/accounts/{id}");
        let named = format!(r#"{{"displayname": "Canary {name}"}}"#);
        setup.call(&admin, Method::PUT, &account, &named).await;
        let url = format!("{account}/app-tokens");
        let phone = r#"{"name": "Phone of Canary"}"#;
        let token = setup.call(&admin, Method::POST, &url, phone).await;
        let token = token.text().await.unwrap();
        let (_, rest) = token.split_once(r#""secret":""#).unwrap();
        secrets.push(rest.split('"').next().unwrap().to_owned());
        let edited = Command::new(env!("CARGO_BIN_EXE_rustical"))
            .args(["principals", "edit", id, "--email"])
            .arg(format!("canary.{name}@example.com"))
            .env_clear()
            .env("CONFIG_FILE", setup.path("none.toml"))
            .env("RUSTICAL_DATA_STORE__SQLITE__DB_URL", setup.path("db"))
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(edited.success());
    }

    let call = async |user: usize, method: &str, path: &str, body: String, status: u16| {
        let method = Method::from_bytes(method.as_bytes()).unwrap();
        let answer = public
            .request(method, format!("http://localhost{path}"))
            .basic_auth(["1001", "1002"][user], Some(&secrets[user]))
            .header("Sec-Fetch-Site", "same-origin")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status().as_u16(), status, "{path} {body}");
    };
    let event = |uid: &str, lines: &str| {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
            DTSTAMP:20260101T000000Z\r\nSUMMARY:Canary\r\n{lines}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    };
    let contact = |uid: &str, lines: &str| {
        format!("BEGIN:VCARD\r\nVERSION:4.0\r\nUID:{uid}\r\nFN:Canary\r\n{lines}\r\nEND:VCARD\r\n")
    };
    let cal = |name: &str| format!("/caldav/principal/1001/cal{name}");
    let book = |name: &str| format!("/carddav/principal/1001/book{name}");
    let shares = "/frontend/user/1001/calendar/cal/shares";
    let named = |root: &str, ns: &str, kind: &str| {
        format!(
            r#"<D:{root} xmlns="{ns}" xmlns:D="DAV:"><D:set><D:prop>{kind}<D:displayname>Canary</D:displayname></D:prop></D:set></D:{root}>"#
        )
    };
    let caldav = "urn:ietf:params:xml:ns:caldav";
    let mkcalendar = named("mkcalendar", caldav, "").replace("D:mkcalendar", "mkcalendar");
    let kind = "<D:resourcetype><D:collection/><addressbook/></D:resourcetype>";
    let mkcol = named("mkcol", "urn:ietf:params:xml:ns:carddav", kind);
    let start = "DTSTART:20260101T100000Z";
    let form = |typed: &str| format!("sharee={typed}&access=read");
    let zone =
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\nX-WR-TIMEZONE:Canary\r\nEND:VCALENDAR\r\n";
    for (method, path, body, status) in [
        ("MKCALENDAR", cal(""), mkcalendar.clone(), 201),
        ("MKCALENDAR", cal(""), mkcalendar, 405),
        ("MKCOL", book(""), mkcol.clone(), 201),
        ("MKCOL", book(""), mkcol, 405),
        (
            "PROPPATCH",
            cal(""),
            named("propertyupdate", caldav, ""),
            207,
        ),
        ("PROPPATCH", cal(""), "<Canary>".to_owned(), 422),
        ("PROPFIND", cal(""), "<Canary/>".to_owned(), 422),
        ("REPORT", cal(""), "<Canary/>".to_owned(), 400),
        // Events
        ("PUT", cal("/a.ics"), event("a", start), 201),
        ("PUT", cal("/b.ics"), event("a", start), 409),
        ("PUT", cal("/c.ics"), "Canary".to_owned(), 403),
        ("PUT", cal("/c.ics"), event("c", "DTSTART:Canary"), 403),
        (
            "PUT",
            cal("/c.ics"),
            event("c", "DTSTART;TZID=Canary:20260101T100000"),
            403,
        ),
        (
            "PUT",
            cal("/c.ics"),
            event("c", &format!("{start}\r\nDURATION:Canary")),
            403,
        ),
        (
            "PUT",
            cal("/c.ics"),
            event("c", &format!("{start}\r\nRRULE:FREQ=Canary")),
            403,
        ),
        (
            "PUT",
            cal("/c.ics"),
            // The parser panics and quotes this
            event(
                "c",
                &format!("{start}\r\nRDATE;VALUE=PERIOD:20260101T100000Z/Canary"),
            ),
            500,
        ),
        (
            "PUT",
            cal("/c.ics"),
            event("c", &format!("{start}\r\nBEGIN:Canary\r\nEND:Canary")),
            403,
        ),
        ("IMPORT", cal("2"), event("c", "DTSTART:Canary"), 400),
        ("IMPORT", cal("2"), zone.to_owned(), 500),
        // Contacts
        ("PUT", book("/a.vcf"), contact("a", "TEL:Canary"), 201),
        ("PUT", book("/b.vcf"), contact("b", "Canary"), 400),
        ("PUT", book("/b.vcf"), contact("b", "BDAY:Canary"), 400),
        ("IMPORT", book("2"), contact("b", "Canary"), 400),
        // Shares
        (
            "POST",
            format!("{shares}/preview"),
            form("canary.ben%40example.com"),
            200,
        ),
        (
            "POST",
            format!("{shares}/preview"),
            form("canary.nobody%40example.com"),
            200,
        ),
        (
            "POST",
            format!("{shares}/add"),
            form("canary.ben%40example.com"),
            200,
        ),
        (
            "POST",
            format!("{shares}/add"),
            form("canary.nobody%40example.com"),
            200,
        ),
        (
            "POST",
            format!("{shares}/add"),
            form("canary.ann%40example.com"),
            200,
        ),
        ("GET", format!("{shares}?typed=canary"), String::new(), 200),
        // Signing in
        (
            "POST",
            "/frontend/login".to_owned(),
            "username=1001&password=canary".to_owned(),
            401,
        ),
        (
            "POST",
            "/frontend/login".to_owned(),
            "username=canary.ann%40example.com&password=canary".to_owned(),
            401,
        ),
        (
            "GET",
            "/frontend/login?redirect_uri=canary".to_owned(),
            String::new(),
            200,
        ),
        (
            "POST",
            "/index.php/login/v2/flow/x".to_owned(),
            "app_name=Canary".to_owned(),
            404,
        ),
    ] {
        call(0, method, &path, body, status).await;
    }
    let shared = "/caldav/principal/1002/cal_shared_by_1001/c.ics".to_owned();
    let view = "kind=calendar&home=1002&name=cal_shared_by_1001&displayname=Canary";
    let view_path = "/frontend/user/1002/sharing/view".to_owned();
    for (method, path, body, status) in [
        ("PUT", shared, event("c", start), 403),
        ("POST", view_path, view.to_owned(), 200),
    ] {
        call(1, method, &path, body, status).await;
    }
    let wrong = public
        .get(format!("http://localhost{}", cal("")))
        .basic_auth("canary.ann@example.com", Some("canary"));
    let status = wrong.send().await.unwrap().status();
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    secrets.swap_remove(0)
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
