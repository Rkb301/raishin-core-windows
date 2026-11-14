fn now() -> i64 {
    crate::observation::now() as i64
}
use crate::inference_policy::{InferenceConfig, valid_provider};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const CONTEXT_POLICY: &str = "Stored history stays local. Each request sends the profile, newest message and recent completed user/reply pairs: at most 24 messages within min(6,000, context tokens minus reply limit minus 512) UTF-8 bytes including role overhead. Older and entire cancelled/failed/interrupted exchanges are omitted, not deleted. Context/reply limits and GPU reserve are fixed for each conversation. Byte budgeting is conservative, not exact token measurement. GPU reserve is a sampled stop policy, not an allocation guarantee.";
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub description: String,
    pub system_prompt: String,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub id: String,
    pub title: String,
    pub profile_id: String,
    pub provider: String,
    pub config: InferenceConfig,
    pub model: String,
    pub created_at: i64,
    pub updated_at: i64,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: String,
    pub role: String,
    pub content: String,
    pub status: String,
    pub created_at: i64,
    pub error: Option<String>,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Detail {
    #[serde(flatten)]
    pub summary: Summary,
    pub messages: Vec<Message>,
    pub omitted_messages: usize,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Boot {
    pub profiles: Vec<Profile>,
    pub providers: Vec<crate::local_providers::ProviderMetadata>,
    pub conversations: Vec<Summary>,
    pub database_path: String,
    pub context_policy: &'static str,
}
pub struct ChatStore {
    db: Connection,
    path: PathBuf,
}
fn error(e: rusqlite::Error) -> String {
    format!("Conversation database unavailable; history was not reset: {e}")
}
fn safe_path(path: &Path) -> Result<(), String> {
    for ancestor in path.ancestors() {
        if ancestor.exists() {
            let meta = std::fs::symlink_metadata(ancestor)
                .map_err(|_| "Conversation storage path unavailable")?;
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return Err("Linked conversation storage paths are not supported".into());
                }
            }
            if meta.file_type().is_symlink() {
                return Err("Linked conversation storage paths are not supported".into());
            }
        }
    }
    Ok(())
}
pub fn valid_id(id: &str) -> Result<(), String> {
    if id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err("Invalid conversation identifier".into())
    }
}
pub fn valid_model(model: &str) -> Result<(), String> {
    if model.is_empty()
        || model.len() > 200
        || !model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:/".contains(&b))
        || model.to_ascii_lowercase().contains("cloud")
    {
        Err("Choose a local model returned by Ollama".into())
    } else {
        Ok(())
    }
}
pub fn valid_provider_model(provider: &str, model: &str) -> Result<(), String> {
    match provider {
        "ollama" => valid_model(model),
        "llamacpp" => crate::llamacpp_provider::valid_model(model),
        _ => Err("Unknown local inference provider".into()),
    }
}
fn summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<Summary> {
    Ok(Summary {
        id: row.get(0)?,
        title: row.get(1)?,
        profile_id: row.get(2)?,
        provider: row.get(3)?,
        model: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
        config: InferenceConfig {
            context_tokens: row.get(7)?,
            gpu_layers: row.get(10)?,
            max_tokens: row.get(8)?,
            vram_reserve_mi_b: row.get(9)?,
        },
    })
}
fn valid_time(at: i64) -> bool {
    (0..=8_640_000_000_000_000).contains(&at)
}
fn validate_summary(s: &Summary) -> Result<(), String> {
    if valid_id(&s.id).is_err()
        || s.title.is_empty()
        || s.title.chars().count() > 100
        || s.title.chars().any(char::is_control)
        || s.profile_id.is_empty()
        || s.profile_id.len() > 64
        || valid_provider(&s.provider).is_err()
        || valid_provider_model(&s.provider, &s.model).is_err()
        || s.config.validate().is_err()
        || (s.provider == "llamacpp" && s.config.gpu_layers.is_some())
        || !valid_time(s.created_at)
        || !valid_time(s.updated_at)
    {
        return Err("Stored conversation metadata is invalid; database was not reset".into());
    }
    Ok(())
}
impl ChatStore {
    pub fn open(directory: PathBuf) -> Result<Self, String> {
        safe_path(&directory)?;
        std::fs::create_dir_all(&directory)
            .map_err(|_| "Cannot create conversation storage directory")?;
        let path = directory.join("conversations.sqlite3");
        safe_path(&path)?;
        for suffix in ["-journal", "-wal", "-shm"] {
            safe_path(&directory.join(format!("conversations.sqlite3{suffix}")))?;
        }
        let mut db = Connection::open(&path).map_err(error)?;
        db.busy_timeout(std::time::Duration::from_secs(2))
            .map_err(error)?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;",
        )
        .map_err(error)?;
        let check: String = db
            .query_row("PRAGMA quick_check", [], |r| r.get(0))
            .map_err(error)?;
        if check != "ok" {
            return Err(
                "Conversation database integrity check failed; history was not reset".into(),
            );
        }
        let version: u32 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(error)?;
        if version > 3 {
            return Err(
                "Conversation database uses a newer unsupported schema; history was not reset"
                    .into(),
            );
        }
        if version == 0 {
            let existing: u32 = db
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type='table'",
                    [],
                    |r| r.get(0),
                )
                .map_err(error)?;
            if existing != 0 {
                return Err(
                    "Unversioned conversation database is not recognized; history was not reset"
                        .into(),
                );
            }
            let tx = db.transaction().map_err(error)?;
            tx.execute_batch("CREATE TABLE profiles(id TEXT PRIMARY KEY,name TEXT NOT NULL,description TEXT NOT NULL,system_prompt TEXT NOT NULL); CREATE TABLE conversations(id TEXT PRIMARY KEY,title TEXT NOT NULL,profile_id TEXT NOT NULL REFERENCES profiles(id),provider TEXT NOT NULL CHECK(provider='ollama'),model TEXT NOT NULL,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL); CREATE TABLE messages(sequence INTEGER PRIMARY KEY AUTOINCREMENT,id TEXT NOT NULL UNIQUE,conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,role TEXT NOT NULL CHECK(role IN ('user','assistant')),content TEXT NOT NULL,status TEXT NOT NULL CHECK(status IN ('complete','generating','failed','cancelled','interrupted')),created_at INTEGER NOT NULL,error TEXT); CREATE INDEX messages_conversation ON messages(conversation_id,sequence); PRAGMA user_version=1;").map_err(error)?;
            let profiles: Vec<Profile> = serde_json::from_str(include_str!("profiles.json"))
                .map_err(|_| "Bundled profiles invalid")?;
            for p in profiles {
                tx.execute(
                    "INSERT INTO profiles VALUES (?1,?2,?3,?4)",
                    params![p.id, p.name, p.description, p.system_prompt],
                )
                .map_err(error)?;
            }
            tx.commit().map_err(error)?;
        }
        if version < 2 {
            let tx = db.transaction().map_err(error)?;
            tx.execute_batch("ALTER TABLE conversations ADD COLUMN omitted_messages INTEGER NOT NULL DEFAULT 0; PRAGMA user_version=2;").map_err(error)?;
            tx.commit().map_err(error)?;
        }
        if version < 3 {
            // Backup is a transactionally consistent SQLite snapshot, not a raw file copy
            // that could omit WAL contents. Never overwrite an earlier backup.
            let backup = directory.join(format!("conversations.pre-v3-{}.sqlite3", now()));
            safe_path(&backup)?;
            if backup.exists() {
                return Err("Migration backup already exists; database was not migrated".into());
            }
            db.execute("VACUUM INTO ?1", [backup.to_string_lossy().as_ref()])
                .map_err(error)?;
            db.execute_batch("PRAGMA foreign_keys=OFF;")
                .map_err(error)?;
            let migration = (|| -> Result<(), String> {
                let tx = db.transaction().map_err(error)?;
                tx.execute_batch("CREATE TABLE conversations_v3(id TEXT PRIMARY KEY,title TEXT NOT NULL,profile_id TEXT NOT NULL REFERENCES profiles(id),provider TEXT NOT NULL CHECK(provider IN ('ollama','llamacpp')),model TEXT NOT NULL,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL,omitted_messages INTEGER NOT NULL DEFAULT 0,context_tokens INTEGER NOT NULL DEFAULT 8192 CHECK(context_tokens IN (4096,8192,12288,16384)),max_tokens INTEGER NOT NULL DEFAULT 1024 CHECK(max_tokens BETWEEN 128 AND 2048),vram_reserve_mib INTEGER NOT NULL DEFAULT 1536 CHECK(vram_reserve_mib IN (1024,1536,2048)),gpu_layers INTEGER CHECK(gpu_layers BETWEEN 0 AND 128)); INSERT INTO conversations_v3(id,title,profile_id,provider,model,created_at,updated_at,omitted_messages) SELECT id,title,profile_id,provider,model,created_at,updated_at,omitted_messages FROM conversations; DROP TABLE conversations; ALTER TABLE conversations_v3 RENAME TO conversations; PRAGMA user_version=3;").map_err(error)?;
                let violations: u32 = tx
                    .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
                        r.get(0)
                    })
                    .map_err(error)?;
                if violations != 0 {
                    return Err(
                        "Migration foreign-key validation failed; transaction rolled back".into(),
                    );
                }
                tx.commit().map_err(error)
            })();
            db.execute_batch("PRAGMA foreign_keys=ON;").map_err(error)?;
            migration?;
        }
        let store = Self { db, path };
        store.profiles()?;
        store.list()?;
        store.validate_contents()?;
        store.db.execute("UPDATE messages SET status='interrupted',error='Application closed before generation completed; partial reply preserved.' WHERE status='generating'",[]).map_err(error)?;
        Ok(store)
    }
    fn validate_contents(&self) -> Result<(), String> {
        let invalid:bool=self.db.query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE length(id)!=32 OR id GLOB '*[^0-9a-fA-F]*' OR role NOT IN ('user','assistant') OR status NOT IN ('complete','generating','failed','cancelled','interrupted') OR length(CAST(content AS BLOB))>65536 OR length(CAST(error AS BLOB))>4096 OR typeof(created_at)!='integer' OR created_at<0 OR created_at>8640000000000000) OR EXISTS(SELECT 1 FROM conversations WHERE typeof(omitted_messages)!='integer' OR omitted_messages<0 OR omitted_messages>2000) OR EXISTS(SELECT 1 FROM messages GROUP BY conversation_id HAVING count(*)>2000) OR EXISTS(SELECT 1 FROM pragma_foreign_key_check)",[],|r|r.get(0)).map_err(error)?;
        if invalid {
            return Err("Stored conversation data is invalid; database was not reset".into());
        }
        Ok(())
    }
    pub fn profiles(&self) -> Result<Vec<Profile>, String> {
        let profiles = self
            .db
            .prepare("SELECT id,name,description,system_prompt FROM profiles ORDER BY id LIMIT 51")
            .map_err(error)?
            .query_map([], |r| {
                Ok(Profile {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    description: r.get(2)?,
                    system_prompt: r.get(3)?,
                })
            })
            .map_err(error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(error)?;
        if profiles.is_empty()
            || profiles.len() > 50
            || profiles.iter().any(|p| {
                p.id.is_empty()
                    || p.id.len() > 64
                    || p.name.len() > 100
                    || p.description.len() > 500
                    || p.system_prompt.is_empty()
                    || p.system_prompt.len() > 2000
            })
        {
            return Err("Stored conversation profiles are invalid; database was not reset".into());
        }
        Ok(profiles)
    }
    pub fn boot(&self) -> Result<Boot, String> {
        Ok(Boot {
            profiles: self.profiles()?,
            providers: crate::local_providers::metadata(),
            conversations: self.list()?,
            database_path: self.path.to_string_lossy().into(),
            context_policy: CONTEXT_POLICY,
        })
    }
    pub fn list(&self) -> Result<Vec<Summary>, String> {
        let list=self.db.prepare("SELECT id,title,profile_id,provider,model,created_at,updated_at,context_tokens,max_tokens,vram_reserve_mib,gpu_layers FROM conversations ORDER BY updated_at DESC,id LIMIT 501").map_err(error)?.query_map([],summary).map_err(error)?.collect::<Result<Vec<_>,_>>().map_err(error)?;
        if list.len() > 500 {
            return Err(
                "Stored conversation count exceeds supported limit; database was not reset".into(),
            );
        }
        for s in &list {
            validate_summary(s)?;
        }
        Ok(list)
    }
    fn new_id(&self) -> Result<String, String> {
        self.db
            .query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))
            .map_err(error)
    }
    pub fn create(&mut self, profile_id: &str, model: &str) -> Result<Detail, String> {
        self.create_config(profile_id, model, "ollama", InferenceConfig::default())
    }
    pub fn create_config(
        &mut self,
        profile_id: &str,
        model: &str,
        provider: &str,
        config: InferenceConfig,
    ) -> Result<Detail, String> {
        valid_provider(provider)?;
        valid_provider_model(provider, model)?;
        config.validate()?;
        if provider == "llamacpp" && config.gpu_layers.is_some() {
            return Err(
                "llama.cpp offload is configured on the manually started server, not per request"
                    .into(),
            );
        }
        if !self.profiles()?.iter().any(|p| p.id == profile_id) {
            return Err("Unknown conversation profile".into());
        }
        if self.list()?.len() >= 500 {
            return Err(
                "Conversation limit reached (500); delete an unwanted conversation first".into(),
            );
        }
        let id = self.new_id()?;
        let at = now();
        self.db
            .execute(
                "INSERT INTO conversations(id,title,profile_id,provider,model,created_at,updated_at,context_tokens,max_tokens,vram_reserve_mib,gpu_layers) VALUES(?1,'New conversation',?2,?5,?3,?4,?4,?6,?7,?8,?9)",
                params![id, profile_id, model, at,provider,config.context_tokens,config.max_tokens,config.vram_reserve_mi_b,config.gpu_layers],
            )
            .map_err(error)?;
        self.open_conversation(&id)
    }
    pub fn open_conversation(&self, id: &str) -> Result<Detail, String> {
        valid_id(id)?;
        let s=self.db.query_row("SELECT id,title,profile_id,provider,model,created_at,updated_at,context_tokens,max_tokens,vram_reserve_mib,gpu_layers FROM conversations WHERE id=?1",[id],summary).optional().map_err(error)?.ok_or("Conversation not found")?;
        validate_summary(&s)?;
        let messages=self.db.prepare("SELECT id,role,content,status,created_at,error FROM messages WHERE conversation_id=?1 ORDER BY sequence LIMIT 2001").map_err(error)?.query_map([id],|r|Ok(Message{id:r.get(0)?,role:r.get(1)?,content:r.get(2)?,status:r.get(3)?,created_at:r.get(4)?,error:r.get(5)?})).map_err(error)?.collect::<Result<Vec<_>,_>>().map_err(error)?;
        if messages.len() > 2000
            || messages.iter().any(|m| {
                valid_id(&m.id).is_err()
                    || !matches!(m.role.as_str(), "user" | "assistant")
                    || !matches!(
                        m.status.as_str(),
                        "complete" | "generating" | "failed" | "cancelled" | "interrupted"
                    )
                    || m.content.len() > 65536
                    || m.error.as_ref().is_some_and(|e| e.len() > 4096)
                    || !valid_time(m.created_at)
            })
        {
            return Err("Stored conversation messages are invalid; database was not reset".into());
        }
        Ok(Detail {
            summary: s,
            messages,
            omitted_messages: self
                .db
                .query_row(
                    "SELECT omitted_messages FROM conversations WHERE id=?1",
                    [id],
                    |r| r.get::<_, u32>(0),
                )
                .map_err(error)? as usize,
        })
    }
    pub fn rename(&mut self, id: &str, title: &str) -> Result<Summary, String> {
        self.open_conversation(id)?;
        let title = title.trim();
        if title.is_empty() || title.chars().count() > 100 || title.chars().any(char::is_control) {
            return Err("Title must contain 1–100 visible characters".into());
        }
        self.db
            .execute(
                "UPDATE conversations SET title=?1,updated_at=?2 WHERE id=?3",
                params![title, now(), id],
            )
            .map_err(error)?;
        Ok(self.open_conversation(id)?.summary)
    }
    pub fn delete(&mut self, id: &str, confirmed: bool) -> Result<(), String> {
        if !confirmed {
            return Err("Explicit deletion confirmation required".into());
        }
        self.open_conversation(id)?;
        self.db
            .execute("DELETE FROM conversations WHERE id=?1", [id])
            .map_err(error)?;
        Ok(())
    }
    pub fn begin(&mut self, id: &str, content: &str) -> Result<(Detail, Message), String> {
        let detail = self.open_conversation(id)?;
        if detail.messages.len() >= 2000 {
            return Err(
                "Conversation limit reached (2,000 messages); start another conversation".into(),
            );
        }
        if content.trim().is_empty() || content.len() > 3000 {
            return Err("Message must contain 1–3,000 UTF-8 bytes".into());
        }
        let user_id = self.new_id()?;
        let message = Message {
            id: self.new_id()?,
            role: "assistant".into(),
            content: String::new(),
            status: "generating".into(),
            created_at: now(),
            error: None,
        };
        let tx = self.db.transaction().map_err(error)?;
        tx.execute("INSERT INTO messages(id,conversation_id,role,content,status,created_at) VALUES(?1,?2,'user',?3,'complete',?4)",params![user_id,id,content,now()]).map_err(error)?;
        tx.execute("INSERT INTO messages(id,conversation_id,role,content,status,created_at) VALUES(?1,?2,'assistant','','generating',?3)",params![message.id,id,message.created_at]).map_err(error)?;
        let mut title = content
            .chars()
            .filter(|c| !c.is_control())
            .take(64)
            .collect::<String>();
        if title.trim().is_empty() {
            title = "New conversation".into();
        }
        tx.execute("UPDATE conversations SET updated_at=?1,title=CASE WHEN title='New conversation' THEN ?2 ELSE title END WHERE id=?3",params![now(),title,id]).map_err(error)?;
        tx.commit().map_err(error)?;
        Ok((self.open_conversation(id)?, message))
    }
    pub fn save_context(&mut self, id: &str, omitted: usize) -> Result<(), String> {
        self.db
            .execute(
                "UPDATE conversations SET omitted_messages=?1 WHERE id=?2",
                params![omitted as u32, id],
            )
            .map_err(error)?;
        Ok(())
    }
    pub fn save_reply(&mut self, id: &str, message: &Message) -> Result<(), String> {
        let tx = self.db.transaction().map_err(error)?;
        tx.execute(
            "UPDATE messages SET content=?1,status=?2,error=?3 WHERE id=?4 AND conversation_id=?5",
            params![
                message.content,
                message.status,
                message.error,
                message.id,
                id
            ],
        )
        .map_err(error)?;
        tx.execute(
            "UPDATE conversations SET updated_at=?1 WHERE id=?2",
            params![now(), id],
        )
        .map_err(error)?;
        tx.commit().map_err(error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn legacy_database(directory: &Path, provider: &str) {
        let db = Connection::open(directory.join("conversations.sqlite3")).unwrap();
        db.execute_batch("CREATE TABLE profiles(id TEXT PRIMARY KEY,name TEXT NOT NULL,description TEXT NOT NULL,system_prompt TEXT NOT NULL); CREATE TABLE conversations(id TEXT PRIMARY KEY,title TEXT NOT NULL,profile_id TEXT NOT NULL REFERENCES profiles(id),provider TEXT NOT NULL,model TEXT NOT NULL,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL,omitted_messages INTEGER NOT NULL DEFAULT 0); CREATE TABLE messages(sequence INTEGER PRIMARY KEY AUTOINCREMENT,id TEXT NOT NULL UNIQUE,conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,role TEXT NOT NULL,content TEXT NOT NULL,status TEXT NOT NULL,created_at INTEGER NOT NULL,error TEXT); CREATE INDEX messages_conversation ON messages(conversation_id,sequence); INSERT INTO profiles VALUES('aster','Aster','saved description','Saved profile prompt'); PRAGMA user_version=2;").unwrap();
        db.execute(
            "INSERT INTO conversations VALUES(?1,'Saved title','aster',?2,'local',123,456,7)",
            params!["a".repeat(32), provider],
        )
        .unwrap();
        for (i, role, status, text) in [
            (1, "user", "complete", "Saved question"),
            (2, "assistant", "cancelled", "Saved partial"),
        ] {
            db.execute(
                "INSERT INTO messages VALUES(?1,?2,?3,?4,?5,?6,123,NULL)",
                params![i, format!("{i:032x}"), "a".repeat(32), role, text, status],
            )
            .unwrap();
        }
    }
    #[test]
    fn schema_two_backup_migration_preserves_history_profiles_and_provider_config() {
        let dir = tempfile::tempdir().unwrap();
        legacy_database(dir.path(), "ollama");
        let mut store = ChatStore::open(dir.path().into()).unwrap();
        let old = store.open_conversation(&"a".repeat(32)).unwrap();
        assert_eq!(old.summary.config, InferenceConfig::default());
        assert_eq!(old.summary.title, "Saved title");
        assert_eq!(old.summary.created_at, 123);
        assert_eq!(old.summary.updated_at, 456);
        assert_eq!(old.omitted_messages, 7);
        assert_eq!(old.messages[0].content, "Saved question");
        assert_eq!(old.messages[1].status, "cancelled");
        assert_eq!(old.messages[1].id, format!("{:032x}", 2));
        assert_eq!(
            store.profiles().unwrap()[0].system_prompt,
            "Saved profile prompt"
        );
        let backups = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("conversations.pre-v3-")
            })
            .collect::<Vec<_>>();
        assert_eq!(backups.len(), 1);
        let backup = Connection::open(backups[0].path()).unwrap();
        assert_eq!(
            backup
                .query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            2
        );
        assert_eq!(
            backup
                .query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            2
        );
        let config = InferenceConfig {
            context_tokens: 4096,
            max_tokens: 512,
            vram_reserve_mi_b: 2048,
            gpu_layers: None,
        };
        let created = store
            .create_config("aster", "C:\\Models\\model.gguf", "llamacpp", config)
            .unwrap();
        drop(store);
        let store = ChatStore::open(dir.path().into()).unwrap();
        assert_eq!(
            store
                .open_conversation(&created.summary.id)
                .unwrap()
                .summary
                .config,
            config
        );
        assert_eq!(
            store
                .open_conversation(&created.summary.id)
                .unwrap()
                .summary
                .provider,
            "llamacpp"
        );
        assert_eq!(store.list().unwrap().len(), 2);
    }
    #[test]
    fn failed_migration_rolls_back_without_dropping_history() {
        let dir = tempfile::tempdir().unwrap();
        legacy_database(dir.path(), "unrecognized");
        assert!(ChatStore::open(dir.path().into()).is_err());
        let db = Connection::open(dir.path().join("conversations.sqlite3")).unwrap();
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            2
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            2
        );
        assert_eq!(
            db.query_row("SELECT provider FROM conversations", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "unrecognized"
        );
    }
    #[test]
    fn provider_config_and_foreign_keys_remain_enforced() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ChatStore::open(dir.path().into()).unwrap();
        assert!(
            store
                .create_config("lyra", "test", "https://remote", InferenceConfig::default())
                .is_err()
        );
        assert!(
            store
                .create_config(
                    "lyra",
                    "test",
                    "llamacpp",
                    InferenceConfig {
                        gpu_layers: Some(24),
                        ..Default::default()
                    }
                )
                .is_err()
        );
        let config = InferenceConfig {
            gpu_layers: Some(24),
            ..Default::default()
        };
        let id = store
            .create_config("lyra", "test", "ollama", config)
            .unwrap()
            .summary
            .id;
        store.begin(&id, "question").unwrap();
        store.delete(&id, true).unwrap();
        assert_eq!(
            store
                .db
                .query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            0
        );
    }
    #[test]
    fn durable_profiles_messages_rename_delete_and_interruption() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = ChatStore::open(dir.path().into()).unwrap();
        let d = s.create("aster", "test:local").unwrap();
        let (_, mut reply) = s
            .begin(&d.summary.id, "<script>alert('x')</script> run a command")
            .unwrap();
        reply.content = "Partial **text**, no authority".into();
        s.save_reply(&d.summary.id, &reply).unwrap();
        s.save_context(&d.summary.id, 1).unwrap();
        s.rename(&d.summary.id, "operator's core").unwrap();
        drop(s);
        let mut s = ChatStore::open(dir.path().into()).unwrap();
        let read = s.open_conversation(&d.summary.id).unwrap();
        assert_eq!(read.summary.title, "operator's core");
        assert_eq!(read.messages[1].status, "interrupted");
        assert_eq!(read.messages[1].content, reply.content);
        assert_eq!(read.omitted_messages, 1);
        assert_eq!(s.profiles().unwrap().len(), 2);
        assert!(s.delete(&d.summary.id, false).is_err());
        s.delete(&d.summary.id, true).unwrap();
        assert!(s.list().unwrap().is_empty());
    }
    #[test]
    fn corrupt_and_future_database_fail_without_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conversations.sqlite3");
        std::fs::write(&path, b"not sqlite, preserve me").unwrap();
        assert!(ChatStore::open(dir.path().into()).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"not sqlite, preserve me");
        let other = tempfile::tempdir().unwrap();
        let s = ChatStore::open(other.path().into()).unwrap();
        s.db.execute_batch("PRAGMA user_version=99").unwrap();
        drop(s);
        assert!(ChatStore::open(other.path().into()).is_err());
    }
    #[test]
    fn validates_ids_content_models_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = ChatStore::open(dir.path().into()).unwrap();
        assert!(s.open_conversation("../../bad").is_err());
        assert!(s.create("unknown", "test").is_err());
        assert!(s.create("lyra", "x:cloud").is_err());
        let d = s.create("lyra", "test").unwrap();
        assert!(s.begin(&d.summary.id, "").is_err());
        assert!(s.begin(&d.summary.id, &"x".repeat(3001)).is_err());
        assert!(s.rename(&d.summary.id, "\n").is_err());
    }
    #[test]
    fn invalid_stored_timestamps_and_message_bounds_fail_visibly() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = ChatStore::open(dir.path().into()).unwrap();
        let id = s.create("aster", "test").unwrap().summary.id;
        s.db.execute(
            "UPDATE conversations SET created_at=?1 WHERE id=?2",
            params![i64::MAX, id],
        )
        .unwrap();
        assert!(s.list().is_err());
        assert!(s.open_conversation(&id).is_err());
        let path = s.path.clone();
        drop(s);
        let before = std::fs::read(&path).unwrap();
        assert!(ChatStore::open(dir.path().into()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let mut s = ChatStore {
            db: Connection::open(&path).unwrap(),
            path,
        };
        s.db.execute("UPDATE conversations SET created_at=0 WHERE id=?1", [&id])
            .unwrap();
        let (_, m) = s.begin(&id, "test").unwrap();
        s.db.execute("UPDATE messages SET created_at=-1 WHERE id=?1", [&m.id])
            .unwrap();
        assert!(s.open_conversation(&id).is_err());
        s.db.execute(
            "UPDATE messages SET created_at=0,content=?1 WHERE id=?2",
            params!["x".repeat(65537), m.id],
        )
        .unwrap();
        assert!(s.open_conversation(&id).is_err());
    }
}
