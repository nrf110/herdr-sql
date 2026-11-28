mod execution;
mod postgres;
mod profiles;
mod sqlite;

use anyhow::{Context, Result, anyhow, bail};
use execution::Session;
use profiles::{Credentials, Store, identity};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_FRAME: usize = 4 * 1024 * 1024;
const JOBS: usize = 8;

fn read_frame(reader: &mut impl BufRead) -> Result<Option<Value>> {
    let mut bytes = Vec::new();
    let n = reader
        .take((MAX_FRAME + 1) as u64)
        .read_until(b'\n', &mut bytes)?;
    if n == 0 {
        return Ok(None);
    }
    if n > MAX_FRAME || bytes.last() != Some(&b'\n') {
        bail!("Invalid or oversized frame (4 MiB limit)");
    }
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn frame(value: &Value) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_FRAME {
        bail!("Response exceeds 4 MiB");
    }
    Ok(bytes)
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| anyhow!("Missing or invalid {key}"))
}

fn secret(value: &Value) -> Option<&str> {
    value["password"].as_str().filter(|s| !s.is_empty())
}

fn redacted(error: anyhow::Error, password: Option<&str>) -> String {
    let message = error.to_string();
    match password.filter(|p| !p.is_empty()) {
        Some(p) => message.replace(p, "[redacted]"),
        None => message,
    }
}

fn diagnostic(directory: &Path, event: &str) {
    let path = directory.join("helper.log");
    if fs::metadata(&path).is_ok_and(|m| m.len() >= 1024 * 1024) {
        return;
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let _ = writeln!(file, "{timestamp} pid={} {event}", std::process::id());
    }
}

struct Writer {
    socket: Mutex<TcpStream>,
    closed: AtomicBool,
}

impl Writer {
    fn send(&self, value: Value) -> Result<()> {
        let bytes = frame(&value)?;
        if self.closed.load(Ordering::Acquire) {
            bail!("Owner disconnected");
        }
        let mut stream = self.socket.lock().unwrap();
        if let Err(error) = stream.write_all(&bytes) {
            self.closed.store(true, Ordering::Release);
            let _ = stream.shutdown(Shutdown::Both);
            return Err(error.into());
        }
        Ok(())
    }

    fn reply(&self, id: u64, result: Result<Value>) {
        let reply = match result {
            Ok(value) => json!({"id":id,"ok":true,"value":value}),
            Err(error) => json!({"id":id,"ok":false,"error":error.to_string()}),
        };
        if let Err(error) = self.send(reply) {
            if error.to_string() == "Response exceeds 4 MiB" {
                let _ = self.send(json!({"id":id,"ok":false,"error":"Response exceeds 4 MiB"}));
            }
        }
    }
}

struct Run {
    id: u64,
    args: Value,
    cancel: Arc<AtomicBool>,
}

type Active = Arc<Mutex<Option<(u64, Arc<AtomicBool>)>>>;

struct Console {
    source: String,
    sender: mpsc::Sender<Run>,
    active: Active,
    thread: JoinHandle<()>,
}

impl Console {
    fn stop(self) -> JoinHandle<()> {
        if let Some((_, cancel)) = self.active.lock().unwrap().as_ref() {
            cancel.store(true, Ordering::Release);
        }
        drop(self.sender);
        self.thread
    }
}

type Consoles = Arc<Mutex<HashMap<String, Console>>>;

fn password(directory: &Path, profile: &Value) -> Result<Option<String>> {
    if profile["engine"] != "postgresql" {
        return Ok(None);
    }
    Credentials::new(directory)?.get(field(profile, "id")?)
}

fn console_worker(
    directory: PathBuf,
    source: String,
    active: Active,
    writer: Arc<Writer>,
    receiver: mpsc::Receiver<Run>,
) {
    let mut session: Option<Session> = None;
    while let Ok(run) = receiver.recv() {
        let result = (|| {
            if run.cancel.load(Ordering::Acquire) {
                return Ok(json!({"state":session.as_ref().map_or("idle", Session::state)}));
            }
            if session.is_none() {
                let profile = Store::new(&directory)?.get(&source)?;
                let password = password(&directory, &profile)?;
                session = Some(Session::new(profile, password));
            }
            let session = session.as_mut().unwrap();
            let sql = field(&run.args, "sql")?;
            let mode = field(&run.args, "mode")?;
            let caret = run.args["caret"].as_u64().unwrap_or(0) as usize;
            session.run(sql, mode, caret, &run.cancel, |value| {
                writer.send(json!({"id":run.id,"event":"result","value":value}))
            })
        })();
        *active.lock().unwrap() = None;
        writer.reply(run.id, result);
    }
}

fn start_run(
    directory: &Path,
    consoles: &Consoles,
    writer: &Arc<Writer>,
    id: u64,
    args: Value,
) -> Result<()> {
    let name = field(&args, "console")?.to_owned();
    let source = field(&args, "source")?.to_owned();
    let mut consoles = consoles.lock().unwrap();
    let console = if let Some(existing) = consoles.get_mut(&name) {
        if existing.source != source {
            bail!("Console is bound to another source");
        }
        existing
    } else {
        let (sender, receiver) = mpsc::channel();
        let active = Arc::new(Mutex::new(None));
        let worker_active = active.clone();
        let worker_writer = writer.clone();
        let path = directory.to_owned();
        let worker_source = source.clone();
        let thread = thread::Builder::new()
            .name("sql-console".into())
            .spawn(move || {
                console_worker(path, worker_source, worker_active, worker_writer, receiver)
            })?;
        consoles.entry(name).or_insert(Console {
            source,
            sender,
            active,
            thread,
        })
    };
    let mut active = console.active.lock().unwrap();
    if active.is_some() {
        bail!("Console is already running");
    }
    let cancel = Arc::new(AtomicBool::new(false));
    *active = Some((id, cancel.clone()));
    if console.sender.send(Run { id, args, cancel }).is_err() {
        *active = None;
        bail!("Console disconnected; reconnect before running SQL");
    }
    Ok(())
}

fn stop_source(consoles: &Consoles, source: &str) {
    let handles = {
        let mut consoles = consoles.lock().unwrap();
        let names: Vec<_> = consoles
            .iter()
            .filter(|(_, c)| c.source == source)
            .map(|(name, _)| name.clone())
            .collect();
        names
            .into_iter()
            .filter_map(|name| consoles.remove(&name))
            .map(Console::stop)
            .collect::<Vec<_>>()
    };
    for handle in handles {
        let _ = handle.join();
    }
}

fn operation(
    directory: &Path,
    consoles: &Consoles,
    op: &str,
    args: &Value,
    closed: &AtomicBool,
) -> Result<Value> {
    if op == "test" {
        return test_process(directory, args, closed);
    }
    let store = Store::new(directory)?;
    if op == "profiles" {
        return store.list();
    }
    if op == "save" {
        let proposed = &args["profile"];
        let before = proposed["id"]
            .as_str()
            .map(|id| store.get(id))
            .transpose()?;
        let profile = store.save(proposed)?;
        let id = field(&profile, "id")?;
        let change = (|| {
            if profile["engine"] == "postgresql" && secret(args).is_some() {
                Credentials::new(directory)?.set(id, secret(args))?;
            } else if before.as_ref().is_some_and(|old| {
                old["engine"] == "postgresql" && identity(old) != identity(&profile)
            }) {
                Credentials::new(directory)?.set(id, None)?;
            }
            Ok::<_, anyhow::Error>(())
        })();
        if let Err(error) = change {
            if let Some(before) = before {
                store.save(&before)?;
            } else {
                store.remove(id)?;
            }
            return Err(error);
        }
        return Ok(profile);
    }
    let source = field(args, "source")?;
    let profile = store.get(source)?;
    match op {
        "remove" => {
            if profile["engine"] == "postgresql" {
                Credentials::new(directory)?.set(source, None)?;
            }
            store.remove(source)?;
            stop_source(consoles, source);
            Ok(Value::Null)
        }
        "credentials" => {
            if profile["engine"] != "postgresql" {
                bail!("Passwords are only used by PostgreSQL sources");
            }
            Credentials::new(directory)?.set(source, secret(args))?;
            Ok(Value::Null)
        }
        "drafts" => store.drafts(source),
        "saveDraft" => store.save_draft(
            source,
            field(args, "name")?,
            field(args, "text")?,
            args["id"].as_str(),
        ),
        "schemas" | "objects" | "describe" | "preview" => {
            if profile["engine"] == "sqlite" {
                sqlite::catalog(op, &profile, args)
            } else {
                let password = password(directory, &profile)?;
                postgres::catalog(op, &profile, password.as_deref(), args)
                    .map_err(|e| anyhow!(redacted(e, password.as_deref())))
            }
        }
        _ => bail!("Unknown operation"),
    }
}

fn test_connection(directory: &Path, args: &Value) -> Result<()> {
    let store = Store::new(directory)?;
    let profile = Store::validate(&args["profile"])?;
    if profile["engine"] == "sqlite" {
        return sqlite::test(&profile);
    }
    let mut saved = None;
    if secret(args).is_none() {
        if let Some(id) = args["profile"]["id"].as_str() {
            let before = store.get(id)?;
            if identity(&before) == identity(&profile) {
                saved = password(directory, &before)?;
            }
        }
    }
    let password = secret(args).or(saved.as_deref());
    postgres::test(&profile, password).map_err(|error| {
        let text = redacted(error, password);
        if password.is_none() && text.contains("no password supplied") {
            anyhow!("PostgreSQL is reachable, but requires a password. Enter it in the Password field and save the data source, or configure a libpq password file.")
        } else { anyhow!(text) }
    })
}

fn test_process(directory: &Path, args: &Value, closed: &AtomicBool) -> Result<Value> {
    let bytes = frame(args)?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg("test")
        .arg(directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let input = thread::spawn(move || stdin.write_all(&bytes));
    let output = thread::spawn(move || read_frame(&mut BufReader::new(stdout)));
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait()? {
            input
                .join()
                .map_err(|_| anyhow!("Connection test input stopped"))??;
            let response = output
                .join()
                .map_err(|_| anyhow!("Connection test output stopped"))??;
            if !status.success() {
                bail!("Connection test process stopped unexpectedly");
            }
            let response =
                response.ok_or_else(|| anyhow!("Connection test process stopped unexpectedly"))?;
            if response["ok"] == true {
                return Ok(Value::Null);
            }
            bail!(
                "{}",
                response["error"]
                    .as_str()
                    .unwrap_or("Connection test failed")
            );
        }
        if closed.load(Ordering::Acquire) || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "Connection test timed out. Check the host, port, SSL settings and any Keychain prompt."
            );
        }
        thread::sleep(Duration::from_millis(25));
    }
}

struct Job {
    id: u64,
    op: String,
    args: Value,
}

fn serve_owner(
    directory: &Path,
    socket: TcpStream,
    mut reader: BufReader<TcpStream>,
) -> Result<()> {
    let writer = Arc::new(Writer {
        socket: Mutex::new(socket.try_clone()?),
        closed: AtomicBool::new(false),
    });
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    let consoles: Consoles = Default::default();
    let (jobs, receiver) = mpsc::sync_channel::<Job>(64);
    let receiver = Arc::new(Mutex::new(receiver));
    let mut workers = Vec::new();
    for _ in 0..JOBS {
        let receiver = receiver.clone();
        let writer = writer.clone();
        let consoles = consoles.clone();
        let directory = directory.to_owned();
        workers.push(thread::spawn(move || {
            loop {
                let job = receiver.lock().unwrap().recv();
                let Ok(job) = job else {
                    return;
                };
                if writer.closed.load(Ordering::Acquire) {
                    return;
                }
                let result = operation(&directory, &consoles, &job.op, &job.args, &writer.closed)
                    .map_err(|error| anyhow!(redacted(error, secret(&job.args))));
                writer.reply(job.id, result);
            }
        }));
    }
    let outcome = (|| -> Result<()> {
        while let Some(message) = read_frame(&mut reader)? {
            let id = message["id"]
                .as_u64()
                .ok_or_else(|| anyhow!("Invalid request ID"))?;
            let op = field(&message, "op")?;
            let args = message.get("args").cloned().unwrap_or_else(|| json!({}));
            match op {
                "run" => {
                    if let Err(error) = start_run(directory, &consoles, &writer, id, args) {
                        writer.reply(id, Err(error));
                    }
                }
                "cancel" => {
                    let name = field(&args, "console")?;
                    if let Some(console) = consoles.lock().unwrap().get(name) {
                        if let Some((run, cancel)) = console.active.lock().unwrap().as_ref() {
                            if Some(*run) == args["run"].as_u64() {
                                cancel.store(true, Ordering::Release);
                            }
                        }
                    }
                    writer.reply(id, Ok(Value::Null));
                }
                "disconnect" => {
                    let name = field(&args, "console")?;
                    let console = consoles.lock().unwrap().remove(name);
                    if let Some(console) = console {
                        let handle = console.stop();
                        let writer = writer.clone();
                        workers.push(thread::spawn(move || {
                            let _ = handle.join();
                            writer.reply(id, Ok(Value::Null));
                        }));
                    } else {
                        writer.reply(id, Ok(Value::Null));
                    }
                }
                _ => {
                    if jobs
                        .try_send(Job {
                            id,
                            op: op.to_owned(),
                            args,
                        })
                        .is_err()
                    {
                        writer.reply(id, Err(anyhow!("SQL helper is busy; retry the operation")));
                    }
                }
            }
        }
        Ok(())
    })();
    writer.closed.store(true, Ordering::Release);
    let _ = socket.shutdown(Shutdown::Both);
    drop(jobs);
    workers.extend(
        consoles
            .lock()
            .unwrap()
            .drain()
            .map(|(_, console)| console.stop()),
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && workers.iter().any(|handle| !handle.is_finished()) {
        thread::sleep(Duration::from_millis(20));
    }
    diagnostic(
        directory,
        if outcome.is_ok() {
            "owner-eof"
        } else {
            "owner-protocol-or-io-error"
        },
    );
    outcome
}

fn authenticate(
    mut socket: TcpStream,
    token: &str,
    chosen: &AtomicBool,
) -> Result<(TcpStream, BufReader<TcpStream>)> {
    socket.set_nonblocking(false)?;
    let mut reader = BufReader::new(socket.try_clone()?);
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut bytes = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!("Authentication timed out");
        }
        socket.set_read_timeout(Some(remaining))?;
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            bail!("No authentication");
        }
        let newline = buf.iter().position(|byte| *byte == b'\n');
        let count = newline.map_or(buf.len(), |pos| pos + 1);
        if bytes.len() + count > 1024 {
            bail!("Invalid authentication frame");
        }
        bytes.extend_from_slice(&buf[..count]);
        reader.consume(count);
        if newline.is_some() {
            break;
        }
    }
    let auth: Value = serde_json::from_slice(&bytes)?;
    let presented = auth["token"].as_str().unwrap_or("");
    let mut difference = presented.len() ^ token.len();
    for (a, b) in presented.bytes().zip(token.bytes()) {
        difference |= (a ^ b) as usize;
    }
    if difference != 0 {
        bail!("Authentication failed");
    }
    socket.set_read_timeout(None)?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    if chosen
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        bail!("Owner already authenticated");
    }
    if let Err(error) = socket.write_all(&frame(&json!({"ok":true}))?) {
        chosen.store(false, Ordering::Release);
        return Err(error.into());
    }
    Ok((socket, reader))
}

fn serve(directory: &Path) -> Result<()> {
    Store::new(directory)?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|e| anyhow!("Generate capability: {e}"))?;
    let token: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let ready = frame(&json!({"port":listener.local_addr()?.port(),"token":token}))?;
    std::io::stdout().write_all(&ready)?;
    std::io::stdout().flush()?;
    let null = OpenOptions::new().write(true).open("/dev/null")?;
    use std::os::fd::AsRawFd;
    if unsafe { libc::dup2(null.as_raw_fd(), libc::STDOUT_FILENO) } < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    diagnostic(directory, "listening");
    let (tx, rx) = mpsc::channel();
    let chosen = Arc::new(AtomicBool::new(false));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut pending = Vec::<JoinHandle<()>>::new();
    while Instant::now() < deadline {
        if let Ok((socket, reader)) = rx.try_recv() {
            drop(listener);
            diagnostic(directory, "owner-authenticated");
            return serve_owner(directory, socket, reader);
        }
        pending.retain(|handle| !handle.is_finished());
        match listener.accept() {
            Ok((socket, _)) if pending.len() < 16 => {
                let token = token.clone();
                let tx = tx.clone();
                let chosen = chosen.clone();
                pending.push(thread::spawn(move || {
                    if let Ok((socket, reader)) = authenticate(socket, &token, &chosen) {
                        let _ = tx.send((socket, reader));
                    }
                }));
            }
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10))
            }
            Err(error) => return Err(error.into()),
        }
    }
    diagnostic(directory, "no-authenticated-owner");
    Ok(())
}

fn bootstrap(directory: &Path) -> Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("serve")
        .arg(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    let ready = read_frame(&mut BufReader::new(child.stdout.take().unwrap()))?
        .context("SQL helper did not start")?;
    std::io::stdout().write_all(&frame(&ready)?)?;
    Ok(())
}

fn main() -> Result<()> {
    unsafe {
        libc::umask(0o077);
    }
    let mut args = std::env::args_os().skip(1);
    let mode = args.next().context("Missing helper operation")?;
    let libpq = unsafe { pq_sys::PQlibVersion() };
    if libpq < 170000 {
        bail!("libpq 17 or newer is required (found library version {libpq})");
    }
    if mode == "--version" {
        println!("herdr-sql-helper {} (libpq {libpq})", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let directory = PathBuf::from(args.next().context("Missing data directory")?);
    fs::create_dir_all(&directory)?;
    match mode.to_str() {
        Some("bootstrap") => bootstrap(&directory),
        Some("serve") => serve(&directory),
        Some("test") => {
            let args = read_frame(&mut std::io::stdin().lock())?.context("Missing test input")?;
            let result = match test_connection(&directory, &args) {
                Ok(()) => json!({"ok":true}),
                Err(error) => json!({"ok":false,"error":redacted(error,secret(&args))}),
            };
            std::io::stdout().write_all(&frame(&result)?)?;
            Ok(())
        }
        _ => bail!("Unknown helper operation"),
    }
}
