use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use uuid::Uuid;

const BIN: &str = env!("CARGO_BIN_EXE_herdr-sql-helper");

struct Client {
    socket: TcpStream,
    reader: BufReader<TcpStream>,
    next: u64,
}

impl Client {
    fn new(directory: &Path) -> Self {
        let output = Command::new(BIN)
            .arg("bootstrap")
            .arg(directory)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let info: Value = serde_json::from_slice(&output.stdout).unwrap();
        let socket =
            TcpStream::connect(("127.0.0.1", info["port"].as_u64().unwrap() as u16)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(25)))
            .unwrap();
        let mut client = Self {
            reader: BufReader::new(socket.try_clone().unwrap()),
            socket,
            next: 0,
        };
        client.send(json!({"token": info["token"]}));
        assert_eq!(client.read(), json!({"ok":true}));
        client
    }
    fn send(&mut self, value: Value) {
        serde_json::to_writer(&mut self.socket, &value).unwrap();
        self.socket.write_all(b"\n").unwrap();
    }
    fn read(&mut self) -> Value {
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
    fn request(&mut self, op: &str, args: Value) -> u64 {
        self.next += 1;
        self.send(json!({"id":self.next,"op":op,"args":args}));
        self.next
    }
    fn collect(&mut self, id: u64) -> Result<(Value, Vec<Value>), String> {
        let mut events = Vec::new();
        loop {
            let msg = self.read();
            assert_eq!(msg["id"], id, "{msg}");
            if msg["event"] == "result" {
                events.push(msg["value"].clone());
            } else if msg["ok"] == true {
                return Ok((msg["value"].clone(), events));
            } else {
                return Err(msg["error"].as_str().unwrap_or("Unknown error").to_owned());
            }
        }
    }
    fn call(&mut self, op: &str, args: Value) -> Result<Value, String> {
        let id = self.request(op, args);
        self.collect(id).map(|v| v.0)
    }
    fn close(&self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.close();
    }
}

struct Fixture {
    directory: PathBuf,
    client: Client,
    source: String,
    profile: Value,
    schema: &'static str,
    pg: bool,
}
impl Fixture {
    fn new(pg: bool) -> Self {
        let directory = std::env::temp_dir().join(format!("herdr-sql-test-{}", Uuid::new_v4()));
        fs::create_dir(&directory).unwrap();
        let mut client = Client::new(&directory);
        let (profile, password, schema) = if pg {
            let port = std::env::var("HERDR_SQL_TEST_PGPORT")
                .expect("HERDR_SQL_TEST_PGPORT required")
                .parse::<u16>()
                .unwrap();
            (
                json!({"name":"Test","engine":"postgresql","dialect":"ansi","host":"127.0.0.1","port":port,"database":"postgres","user":"postgres","sslmode":"disable"}),
                json!("sql-test"),
                "public",
            )
        } else {
            let path = directory.join("db.sqlite3");
            rusqlite::Connection::open(&path).unwrap();
            (
                json!({"name":"Test","engine":"sqlite","dialect":"ansi","path":path}),
                Value::Null,
                "main",
            )
        };
        let profile = client
            .call("save", json!({"profile":profile,"password":password}))
            .unwrap();
        let source = profile["id"].as_str().unwrap().to_owned();
        let mut fixture = Self {
            directory,
            client,
            source,
            profile,
            schema,
            pg,
        };
        let events = fixture.run("DROP VIEW IF EXISTS author_view; DROP TABLE IF EXISTS books; DROP TABLE IF EXISTS authors; DROP TABLE IF EXISTS \"odd.\"\"name\"; CREATE TABLE authors(id INTEGER PRIMARY KEY, name TEXT); CREATE TABLE books(id INTEGER PRIMARY KEY, author_id INTEGER REFERENCES authors(id)); CREATE INDEX books_author ON books(author_id); CREATE VIEW author_view AS SELECT name FROM authors; CREATE TABLE \"odd.\"\"name\"(id INTEGER);", "a", "script", 0);
        assert_eq!(events.len(), 9, "{events:?}");
        assert!(events.iter().all(|e| e["error"].is_null()), "{events:?}");
        fixture
    }
    fn run(&mut self, sql: &str, console: &str, mode: &str, caret: usize) -> Vec<Value> {
        let request = self.client.request(
            "run",
            json!({"source":self.source,"console":console,"sql":sql,"mode":mode,"caret":caret}),
        );
        self.client.collect(request).unwrap().1
    }
    fn script(&mut self, sql: &str) -> Vec<Value> {
        self.run(sql, "a", "script", 0)
    }
    fn catalog(&mut self, op: &str, name: Option<&str>) -> Value {
        self.client
            .call(
                op,
                json!({"source":self.source,"schema":self.schema,"name":name}),
            )
            .unwrap()
    }
    fn restart(&mut self) {
        self.client.close();
        self.client = Client::new(&self.directory);
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.client.close();
        let mut cleanup = Client::new(&self.directory);
        let _ = cleanup.call("remove", json!({"source":self.source}));
        cleanup.close();
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn catalog(f: &mut Fixture) {
    assert!(
        f.catalog("schemas", None)
            .as_array()
            .unwrap()
            .contains(&json!(f.schema))
    );
    let objects = f.catalog("objects", None);
    assert!(
        objects
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["name"] == "odd.\"name")
    );
    assert!(
        objects
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["name"] == "author_view" && o["kind"] == "view")
    );
    let book = f.catalog("describe", Some("books"));
    assert_eq!(
        book["columns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].clone())
            .collect::<Vec<_>>(),
        vec![json!("id"), json!("author_id")]
    );
    assert!(
        book["keys"]
            .as_array()
            .unwrap()
            .iter()
            .any(|k| k["kind"] == "foreign" && k["columns"] == json!(["author_id"]))
    );
    assert!(
        book["indexes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["columns"] == json!(["author_id"]))
    );
    let preview = f.catalog("preview", Some("odd.\"name"));
    assert_eq!(preview["columns"], json!(["id"]));
    assert_eq!(preview["rows"], json!([]));
    f.run(
        "ALTER TABLE authors ADD COLUMN email TEXT",
        "b",
        "script",
        0,
    );
    assert!(
        f.catalog("describe", Some("authors"))["columns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "email")
    );
}

fn results(f: &mut Fixture) {
    assert_eq!(
        f.run("SELECT '🍋;x' AS fruit", "a", "selection", 0)[0]["rows"],
        json!([["🍋;x"]])
    );
    let sql = "SELECT '🍋'; SELECT 42; INSERT INTO authors VALUES (1,'no');";
    let caret = sql[..sql.find("42").unwrap()].chars().count();
    assert_eq!(f.run(sql, "a", "caret", caret)[0]["rows"], json!([["42"]]));
    assert_eq!(
        f.script("SELECT count(*) FROM authors")[0]["rows"],
        json!([["0"]])
    );
    assert!(f.run("  ", "a", "selection", 0).is_empty());
    let value = &f.script("SELECT NULL AS a, '' AS a, 9007199254740993 AS n")[0];
    assert_eq!(value["columns"], json!(["a", "a", "n"]));
    assert_eq!(value["rows"], json!([[null, "", "9007199254740993"]]));
    let zero = &f.script("SELECT name FROM authors")[0];
    assert_eq!(zero["columns"], json!(["name"]));
    assert_eq!(zero["rows"], json!([]));
    let large = &f.script(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<501) SELECT i FROM n",
    )[0];
    assert_eq!(large["rows"].as_array().unwrap().len(), 500);
    assert_eq!(large["truncated"], true);
}

fn sessions(f: &mut Fixture) {
    f.script("CREATE TEMP TABLE temp_test(i INTEGER); INSERT INTO temp_test VALUES (7)");
    assert_eq!(
        f.script("SELECT i FROM temp_test")[0]["rows"],
        json!([["7"]])
    );
    assert!(f.run("SELECT i FROM temp_test", "b", "script", 0)[0]["error"].is_string());
    f.script("BEGIN; INSERT INTO authors VALUES (1,'test'); ROLLBACK;");
    assert_eq!(
        f.run("SELECT count(*) FROM authors", "b", "script", 0)[0]["rows"],
        json!([["0"]])
    );
    let events=f.script("INSERT INTO authors VALUES (2,'yes'); SELECT * FROM nonexistent; INSERT INTO authors VALUES (3,'no');");
    assert_eq!(events.len(), 2);
    assert!(events[1]["error"].is_string());
    assert_eq!(
        f.script("SELECT id FROM authors")[0]["rows"],
        json!([["2"]])
    );
}

fn cancel(f: &mut Fixture) {
    let long = if f.pg {
        "SELECT pg_sleep(30)"
    } else {
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1000000000) SELECT sum(i) FROM n"
    };
    let run=f.client.request("run",json!({"source":f.source,"console":"a","sql":format!("SELECT 1; {long}; SELECT 3"),"mode":"script","caret":0}));
    assert_eq!(f.client.read()["value"]["rows"], json!([["1"]]));
    let other = f.client.request(
        "run",
        json!({"source":f.source,"console":"b","sql":"SELECT 2","mode":"script","caret":0}),
    );
    let cancel = f.client.request("cancel", json!({"console":"a","run":run}));
    let mut waiting = vec![run, other, cancel];
    let mut other_rows = Value::Null;
    while !waiting.is_empty() {
        let msg = f.client.read();
        let id = msg["id"].as_u64().unwrap();
        if msg["event"] == "result" {
            if id == other {
                other_rows = msg["value"]["rows"].clone();
            }
            if id == run {
                assert_ne!(msg["value"]["statement"], 3);
            }
        } else {
            assert_eq!(msg["ok"], true, "{msg}");
            waiting.retain(|r| *r != id);
        }
    }
    assert_eq!(other_rows, json!([["2"]]));
    assert_eq!(f.script("SELECT 4")[0]["rows"], json!([["4"]]));
}

fn rollback(f: &mut Fixture) {
    f.script("BEGIN; INSERT INTO authors VALUES (1,'pending')");
    let profiles = f.client.call("profiles", json!({})).unwrap();
    f.restart();
    assert_eq!(f.client.call("profiles", json!({})).unwrap(), profiles);
    assert!(
        f.catalog("schemas", None)
            .as_array()
            .unwrap()
            .contains(&json!(f.schema))
    );
    assert_eq!(
        f.script("SELECT count(*) FROM authors")[0]["rows"],
        json!([["0"]])
    );
}

fn drafts(f: &mut Fixture) {
    let draft = f
        .client
        .call(
            "saveDraft",
            json!({"source":f.source,"name":"Draft","text":"SELECT 1"}),
        )
        .unwrap();
    f.restart();
    assert_eq!(
        f.client.call("profiles", json!({})).unwrap()[0]["id"],
        f.source
    );
    assert_eq!(
        f.client.call("drafts", json!({"source":f.source})).unwrap(),
        json!([draft])
    );
    f.client.call("remove", json!({"source":f.source})).unwrap();
    assert_eq!(f.client.call("profiles", json!({})).unwrap(), json!([]));
    if !f.pg {
        let db = rusqlite::Connection::open(f.profile["path"].as_str().unwrap()).unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM authors", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

#[test]
fn helper_owner_lifecycle() {
    let directory = std::env::temp_dir().join(format!("herdr-sql-test-{}", Uuid::new_v4()));
    fs::create_dir(&directory).unwrap();
    let mut child = Command::new(BIN)
        .arg("serve")
        .arg(&directory)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap();
    let address = ("127.0.0.1", ready["port"].as_u64().unwrap() as u16);
    let stalled = TcpStream::connect(address).unwrap();
    let socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut client = Client {
        reader: BufReader::new(socket.try_clone().unwrap()),
        socket,
        next: 0,
    };
    client.send(json!({"token":ready["token"]}));
    assert_eq!(client.read(), json!({"ok":true}));
    assert_eq!(client.call("profiles", json!({})).unwrap(), json!([]));
    client.close();
    drop(stalled);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(exit) = child.try_wait().unwrap() {
            assert!(exit.success());
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("Helper did not exit after owner EOF");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let log = fs::read_to_string(directory.join("helper.log")).unwrap();
    assert!(log.contains("owner-authenticated") && log.contains("owner-eof"));
    assert!(!log.contains(ready["token"].as_str().unwrap()));
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn legacy_profile_and_draft_catalog() {
    let directory = std::env::temp_dir().join(format!("herdr-sql-test-{}", Uuid::new_v4()));
    fs::create_dir(&directory).unwrap();
    let id = Uuid::new_v4().to_string();
    let draft_id = Uuid::new_v4().to_string();
    let path = directory.join("legacy.sqlite3");
    rusqlite::Connection::open(&path).unwrap();
    let profile = json!({"name":"Legacy","engine":"sqlite","dialect":"ansi","path":path});
    let db = rusqlite::Connection::open(directory.join("profiles.sqlite3")).unwrap();
    db.execute_batch("CREATE TABLE profiles (id TEXT PRIMARY KEY, data TEXT NOT NULL);
        CREATE TABLE drafts (id TEXT PRIMARY KEY, source TEXT NOT NULL REFERENCES profiles(id) ON DELETE CASCADE, name TEXT NOT NULL, text TEXT NOT NULL);").unwrap();
    db.execute(
        "INSERT INTO profiles VALUES (?,?)",
        rusqlite::params![id, profile.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO drafts VALUES (?,?,'Legacy draft','SELECT 42')",
        rusqlite::params![draft_id, id],
    )
    .unwrap();
    drop(db);
    let mut client = Client::new(&directory);
    let mut expected = profile;
    expected["id"] = json!(id);
    assert_eq!(
        client.call("profiles", json!({})).unwrap(),
        json!([expected])
    );
    assert_eq!(
        client.call("drafts", json!({"source":id})).unwrap(),
        json!([{"id":draft_id,"name":"Legacy draft","text":"SELECT 42"}])
    );
    client.close();
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn sqlite_catalog() {
    catalog(&mut Fixture::new(false));
}
#[test]
fn sqlite_results() {
    results(&mut Fixture::new(false));
}
#[test]
fn sqlite_sessions() {
    sessions(&mut Fixture::new(false));
}
#[test]
fn sqlite_cancel() {
    cancel(&mut Fixture::new(false));
}
#[test]
fn sqlite_rollback() {
    rollback(&mut Fixture::new(false));
}
#[test]
fn sqlite_drafts() {
    drafts(&mut Fixture::new(false));
}
#[test]
fn sqlite_invalid_path() {
    let mut f = Fixture::new(false);
    let missing = f.directory.join("missing.db");
    assert!(
        f.client
            .call(
                "test",
                json!({"profile":{"name":"Typo","engine":"sqlite","path":missing}})
            )
            .is_err()
    );
    assert!(!missing.exists());
}
#[test]
fn sqlite_trigger() {
    let mut f = Fixture::new(false);
    let events=f.script("CREATE TRIGGER author_added AFTER INSERT ON authors BEGIN INSERT INTO books VALUES (new.id,new.id); UPDATE authors SET name='trigger;done' WHERE id=new.id; END; INSERT INTO authors VALUES (8,'start'); SELECT name FROM authors;");
    assert_eq!(events.len(), 3);
    assert_eq!(events[2]["rows"], json!([["trigger;done"]]));
}

#[test]
#[ignore = "requires disposable PostgreSQL"]
fn postgres_catalog() {
    catalog(&mut Fixture::new(true));
}
#[test]
#[ignore = "requires disposable PostgreSQL"]
fn postgres_results() {
    results(&mut Fixture::new(true));
}
#[test]
#[ignore = "requires disposable PostgreSQL"]
fn postgres_sessions() {
    sessions(&mut Fixture::new(true));
}
#[test]
#[ignore = "requires disposable PostgreSQL"]
fn postgres_cancel() {
    cancel(&mut Fixture::new(true));
}
#[test]
#[ignore = "requires disposable PostgreSQL"]
fn postgres_rollback() {
    rollback(&mut Fixture::new(true));
}
#[test]
#[ignore = "requires disposable PostgreSQL"]
fn postgres_drafts() {
    drafts(&mut Fixture::new(true));
}
#[test]
#[ignore = "requires disposable PostgreSQL"]
fn postgres_credentials() {
    let mut f = Fixture::new(true);
    f.client
        .call("test", json!({"profile":f.profile,"password":""}))
        .unwrap();
    f.profile["name"] = json!("Renamed");
    f.client
        .call("save", json!({"profile":f.profile,"password":""}))
        .unwrap();
    assert!(
        f.client
            .call(
                "test",
                json!({"profile":f.profile,"password":"not-the-password"})
            )
            .is_err()
    );
    f.restart();
    assert!(
        f.catalog("schemas", None)
            .as_array()
            .unwrap()
            .contains(&json!("public"))
    );
    assert_eq!(f.script("SELECT 1")[0]["rows"], json!([["1"]]));
    f.client
        .call("credentials", json!({"source":f.source,"password":""}))
        .unwrap();
    assert!(
        f.client
            .call("test", json!({"profile":f.profile,"password":""}))
            .unwrap_err()
            .contains("requires a password")
    );
    f.client.call("disconnect", json!({"console":"a"})).unwrap();
    f.client
        .call(
            "credentials",
            json!({"source":f.source,"password":"sql-test"}),
        )
        .unwrap();
    assert_eq!(f.script("SELECT 2")[0]["rows"], json!([["2"]]));
}
#[test]
#[ignore = "requires disposable PostgreSQL"]
fn postgres_address_fallback() {
    let mut f = Fixture::new(true);
    f.profile["host"] = json!("localhost");
    f.client
        .call("save", json!({"profile":f.profile,"password":"sql-test"}))
        .unwrap();
    f.client
        .call("test", json!({"profile":f.profile,"password":""}))
        .unwrap();
    assert_eq!(
        f.run("SELECT 1", "localhost", "script", 0)[0]["rows"],
        json!([["1"]])
    );
}
#[test]
#[ignore = "requires disposable PostgreSQL"]
fn postgres_unresponsive() {
    let mut f = Fixture::new(true);
    let stalled = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    f.profile["port"] = json!(stalled.local_addr().unwrap().port());
    let error = f
        .client
        .call("test", json!({"profile":f.profile,"password":"sql-test"}))
        .unwrap_err();
    assert!(
        error.contains("timeout") || error.contains("timed out"),
        "{error}"
    );
    assert_eq!(f.script("SELECT 1")[0]["rows"], json!([["1"]]));
}
#[test]
#[ignore = "requires disposable PostgreSQL"]
fn postgres_function_and_bad_password() {
    let mut f = Fixture::new(true);
    let events=f.script("CREATE OR REPLACE FUNCTION sql_workbench_test() RETURNS text LANGUAGE plpgsql AS $$ BEGIN RETURN 'inside;body'; END $$; SELECT sql_workbench_test(); DROP FUNCTION sql_workbench_test();");
    assert_eq!(events.len(), 3);
    assert_eq!(events[1]["rows"], json!([["inside;body"]]));
    let secret = "wrong-password-disposable-test";
    let error = f
        .client
        .call("test", json!({"profile":f.profile,"password":secret}))
        .unwrap_err();
    assert!(!error.contains(secret));
    assert!(
        !fs::read(f.directory.join("profiles.sqlite3"))
            .unwrap()
            .windows(secret.len())
            .any(|w| w == secret.as_bytes())
    );
}
