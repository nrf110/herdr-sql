use anyhow::{Result, anyhow, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{OpenOptions, Permissions},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn new(directory: &Path) -> Result<Self> {
        let path = directory.join("profiles.sqlite3");
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)?;
        file.set_permissions(Permissions::from_mode(0o600))?;
        let store = Self { path };
        store.db()?.execute_batch(
            "CREATE TABLE IF NOT EXISTS profiles (id TEXT PRIMARY KEY, data TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS drafts (id TEXT PRIMARY KEY, source TEXT NOT NULL REFERENCES profiles(id) ON DELETE CASCADE, name TEXT NOT NULL, text TEXT NOT NULL);",
        )?;
        Ok(store)
    }

    fn db(&self) -> Result<Connection> {
        let db = Connection::open(&self.path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "foreign_keys", "ON")?;
        Ok(db)
    }

    pub fn validate(profile: &Value) -> Result<Value> {
        let engine = profile["engine"].as_str().unwrap_or("");
        let name = profile["name"].as_str().unwrap_or("").trim();
        let dialect = profile.get("dialect").map_or(Some(engine), Value::as_str);
        ensure!(
            !name.is_empty()
                && matches!(engine, "sqlite" | "postgresql")
                && (dialect == Some("ansi") || dialect == Some(engine)),
            "Enter a name, engine and valid dialect"
        );
        let mut clean = json!({"name": name, "engine": engine, "dialect": dialect});
        if engine == "sqlite" {
            let path = profile["path"].as_str().unwrap_or("");
            ensure!(
                Path::new(path).is_absolute(),
                "Enter an absolute desktop database path"
            );
            clean["path"] = json!(path);
        } else {
            for key in ["host", "database", "user"] {
                let value = profile[key].as_str().unwrap_or("").trim();
                ensure!(!value.is_empty(), "Enter PostgreSQL {key}");
                clean[key] = json!(value);
            }
            clean["port"] = json!(postgres_port(&profile["port"])?);
            let sslmode = match &profile["sslmode"] {
                Value::Null => "verify-full",
                Value::String(mode) if mode.is_empty() => "verify-full",
                Value::String(mode) => mode.as_str(),
                _ => bail!("Invalid SSL mode"),
            };
            ensure!(
                matches!(sslmode, "verify-full" | "verify-ca" | "require" | "disable"),
                "Invalid SSL mode"
            );
            clean["sslmode"] = json!(sslmode);
            if let Some(path) = profile["sslrootcert"]
                .as_str()
                .filter(|path| !path.is_empty())
            {
                clean["sslrootcert"] = json!(path);
            }
        }
        Ok(clean)
    }

    pub fn list(&self) -> Result<Value> {
        let db = self.db()?;
        let mut stmt = db.prepare("SELECT id,data FROM profiles ORDER BY rowid")?;
        let mut rows = stmt.query([])?;
        let mut profiles = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let data: String = row.get(1)?;
            profiles.push(profile_with_id(&data, &id)?);
        }
        Ok(Value::Array(profiles))
    }

    pub fn get(&self, source: &str) -> Result<Value> {
        let data: String = self
            .db()?
            .query_row("SELECT data FROM profiles WHERE id=?", [source], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or_else(|| anyhow!("Data source no longer exists"))?;
        profile_with_id(&data, source)
    }

    pub fn save(&self, profile: &Value) -> Result<Value> {
        let mut clean = Self::validate(profile)?;
        let db = self.db()?;
        let data = serde_json::to_string(&clean)?;
        let id = match &profile["id"] {
            Value::Null => None,
            Value::String(id) if id.is_empty() => None,
            Value::String(id) => Some(id.as_str()),
            _ => bail!("Data source no longer exists"),
        };
        let id = if let Some(id) = id {
            ensure!(
                db.execute("UPDATE profiles SET data=? WHERE id=?", params![data, id])? != 0,
                "Data source no longer exists"
            );
            id.to_owned()
        } else {
            let id = Uuid::new_v4().to_string();
            db.execute("INSERT INTO profiles VALUES (?,?)", params![id, data])?;
            id
        };
        clean["id"] = Value::String(id);
        Ok(clean)
    }

    pub fn remove(&self, source: &str) -> Result<()> {
        self.db()?
            .execute("DELETE FROM profiles WHERE id=?", [source])?;
        Ok(())
    }

    pub fn drafts(&self, source: &str) -> Result<Value> {
        let db = self.db()?;
        let mut stmt =
            db.prepare("SELECT id,name,text FROM drafts WHERE source=? ORDER BY name")?;
        let drafts = stmt
            .query_map([source], |row| {
                Ok(json!({
                    "id": row.get::<_, String>(0)?,
                    "name": row.get::<_, String>(1)?,
                    "text": row.get::<_, String>(2)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Value::Array(drafts))
    }

    pub fn save_draft(
        &self,
        source: &str,
        name: &str,
        text: &str,
        id: Option<&str>,
    ) -> Result<Value> {
        ensure!(!name.trim().is_empty(), "Enter a draft name");
        let db = self.db()?;
        let id = if let Some(id) = id.filter(|id| !id.is_empty()) {
            ensure!(
                db.execute(
                    "UPDATE drafts SET name=?,text=? WHERE id=? AND source=?",
                    params![name, text, id, source],
                )? != 0,
                "Draft no longer exists"
            );
            id.to_owned()
        } else {
            let id = Uuid::new_v4().to_string();
            db.execute(
                "INSERT INTO drafts VALUES (?,?,?,?)",
                params![id, source, name, text],
            )?;
            id
        };
        Ok(json!({"id": id, "name": name, "text": text}))
    }
}

fn postgres_port(value: &Value) -> Result<u16> {
    let port = match value {
        Value::Null | Value::Bool(false) => 5432,
        Value::Bool(true) => 1,
        Value::String(port) if port.is_empty() => 5432,
        Value::String(port) => port
            .trim()
            .parse::<i64>()
            .map_err(|_| anyhow!("Invalid PostgreSQL port"))?,
        Value::Number(port) => {
            let number = port
                .as_f64()
                .ok_or_else(|| anyhow!("Invalid PostgreSQL port"))?;
            if number == 0.0 {
                5432
            } else {
                number.trunc() as i64
            }
        }
        _ => bail!("Invalid PostgreSQL port"),
    };
    ensure!((1..=65535).contains(&port), "Invalid PostgreSQL port");
    Ok(port as u16)
}

fn profile_with_id(data: &str, id: &str) -> Result<Value> {
    let mut profile: Value = serde_json::from_str(data)?;
    profile
        .as_object_mut()
        .ok_or_else(|| anyhow!("Invalid saved profile"))?
        .insert("id".to_owned(), json!(id));
    Ok(profile)
}

pub fn identity(profile: &Value) -> [&Value; 5] {
    ["engine", "host", "port", "database", "user"].map(|key| &profile[key])
}

pub struct Credentials {
    service: String,
}

impl Credentials {
    pub fn new(directory: &Path) -> Result<Self> {
        let directory = directory.canonicalize()?;
        let path = directory
            .to_str()
            .ok_or_else(|| anyhow!("Invalid profile directory"))?;
        let digest = Sha256::digest(path.as_bytes());
        Ok(Self {
            service: format!("Herdr SQL {digest:x}"),
        })
    }

    fn entry(&self, source: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(&self.service, source).map_err(credential_error)
    }

    pub fn get(&self, source: &str) -> Result<Option<String>> {
        match self.entry(source)?.get_password() {
            Ok(password) => Ok(Some(password)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(credential_error(error)),
        }
    }

    pub fn set(&self, source: &str, password: Option<&str>) -> Result<()> {
        let entry = self.entry(source)?;
        if let Some(password) = password.filter(|password| !password.is_empty()) {
            entry.set_password(password).map_err(credential_error)
        } else {
            match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(error) => Err(credential_error(error)),
            }
        }
    }
}

fn credential_error(error: keyring::Error) -> anyhow::Error {
    match error {
        keyring::Error::NoStorageAccess(_) => anyhow!(
            "Cannot access the system credential store. Check that it is unlocked and accessible."
        ),
        keyring::Error::BadEncoding(_) => anyhow!("Saved password is not valid UTF-8"),
        keyring::Error::TooLong(_, _) => {
            anyhow!("Credential exceeds the system credential store limit")
        }
        keyring::Error::Invalid(_, _) => anyhow!("Invalid credential attributes"),
        keyring::Error::Ambiguous(_) => {
            anyhow!("More than one saved credential matches this source")
        }
        _ => anyhow!(
            "System credential store operation failed. Check the Keychain or credential store permissions."
        ),
    }
}
