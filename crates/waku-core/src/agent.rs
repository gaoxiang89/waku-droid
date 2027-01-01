//! Mobile conversations belong to the paired device on the project host.
//! Only live turns have processes. Between turns the provider's own session
//! id is authoritative for context, and SQLite supplies the phone's history.
mod rpc;
mod wire;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use crossbeam_channel::{Sender, bounded};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use waku_protocol::model::unix_time_millis;
use waku_protocol::protocol::{AgentAction, AgentKind};

type Key = (Uuid, Uuid);
type Live = Arc<Mutex<Turn>>;
type Running = Arc<Mutex<HashMap<Key, Live>>>;

pub(crate) struct Agents {
    path: PathBuf,
    running: Running,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chat {
    id: Uuid,
    project_id: Uuid,
    cwd: PathBuf,
    provider: AgentKind,
    native_id: Option<String>,
    model: Option<String>,
    models: Vec<Value>,
    #[serde(default)]
    commands: Vec<Value>,
    #[serde(default)]
    skill_paths: HashMap<String, String>,
    plan: bool,
    title: String,
    updated: u64,
    messages: Vec<Uuid>,
    revision: u64,
    items: Vec<Item>,
}

#[derive(Serialize, Deserialize)]
struct Item {
    #[serde(default)]
    at: u64,
    #[serde(default)]
    elapsed: Option<u64>,
    index: usize,
    revision: u64,
    kind: String,
    text: String,
    detail: String,
    status: String,
}

struct Turn {
    chat: Chat,
    control: Sender<Control>,
    pending: Option<Approval>,
    stopping: bool,
}

enum Control {
    Cancel,
    Reply(Value),
}

struct Approval {
    token: Uuid,
    description: String,
    // A phone may select only an option offered for this exact RPC.
    choices: Vec<(String, Value)>,
}

impl Turn {
    fn snapshot(&self, after: Option<u64>) -> Value {
        let approval = self.pending.as_ref().map(|p| {
            json!({
                "token":p.token,"description":p.description,
                "options":p.choices.iter().map(|(name,_)|name).collect::<Vec<_>>()
            })
        });
        self.chat.snapshot(after, true, approval)
    }

    fn respond(&mut self, token: Uuid, option: &str) -> Result<()> {
        let pending = self
            .pending
            .as_ref()
            .filter(|a| a.token == token)
            .context("审批请求已失效")?;
        let index = option.parse::<usize>()?;
        let (_, reply) = pending.choices.get(index).context("无效的审批选项")?;
        self.control.try_send(Control::Reply(reply.clone()))?;
        self.pending = None;
        Ok(())
    }
}

impl Chat {
    fn summary(&self) -> Value {
        json!({"id":self.id,"projectId":self.project_id,"provider":self.provider,
            "title":self.title,"updated":self.updated,"messageId":self.messages.last(),
            "plan":self.plan,"model":self.model})
    }

    fn snapshot(&self, after: Option<u64>, busy: bool, approval: Option<Value>) -> Value {
        let after = after.unwrap_or_default();
        // A stream can update an earlier tool row in place. Indexes stay
        // stable across rebinding and reconnecting, independent of revision.
        let changed: Vec<_> = self.items.iter().filter(|i| i.revision > after).collect();
        json!({"chat":self.summary(),"busy":busy,"approval":approval,
            "revision":self.revision,"items":changed,"models":self.models,
            "commands":self.commands})
    }

    fn push(&mut self, kind: &str, text: impl Into<String>) -> usize {
        let index = self.items.len();
        self.revision += 1;
        self.items.push(Item {
            at: unix_time_millis(),
            elapsed: None,
            index,
            revision: self.revision,
            kind: kind.into(),
            text: text.into(),
            detail: String::new(),
            status: String::new(),
        });
        index
    }

    fn edit(&mut self, index: usize) -> &mut Item {
        self.revision += 1;
        self.items[index].revision = self.revision;
        &mut self.items[index]
    }

    fn finish(&mut self, result: Result<()>, cancelled: bool) {
        if let Some(index) = self.items.iter().rposition(|row| row.kind == "user") {
            let elapsed = unix_time_millis().saturating_sub(self.items[index].at);
            self.edit(index).elapsed = Some(elapsed);
        }
        for index in 0..self.items.len() {
            if self.items[index].status == "running" {
                self.edit(index).status = if cancelled || result.is_err() {
                    "stopped"
                } else {
                    "done"
                }
                .into();
            }
        }
        if cancelled {
            self.push("notice", "已停止");
        } else if let Err(err) = result {
            self.push(
                "error",
                format!("{err:#}").chars().take(2000).collect::<String>(),
            );
        }
        self.updated = unix_time_millis();
    }
}

fn db(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        crate::fs_ext::create_private_dir_all(parent)?;
    }
    let conn = Connection::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    conn.busy_timeout(Duration::from_secs(3))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS chats(
        owner TEXT NOT NULL, id TEXT NOT NULL, summary TEXT NOT NULL,
        body TEXT NOT NULL, PRIMARY KEY(owner,id))",
    )?;
    Ok(conn)
}

fn save(conn: &Connection, owner: Uuid, chat: &Chat) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO chats(owner,id,summary,body) VALUES(?,?,?,?)",
        params![
            owner.to_string(),
            chat.id.to_string(),
            chat.summary().to_string(),
            serde_json::to_string(chat)?
        ],
    )?;
    Ok(())
}

fn load(conn: &Connection, (owner, id): Key) -> Result<Option<Chat>> {
    let body: Option<String> = conn
        .query_row(
            "SELECT body FROM chats WHERE owner=? AND id=?",
            params![owner.to_string(), id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(body.map(|s| serde_json::from_str(&s)).transpose()?)
}

fn cached_commands(conn: &Connection, owner: Uuid, cwd: &Path) -> Value {
    let mut best_agy: Option<(bool, u64, Vec<Value>)> = None;
    let mut best_codex: Option<(bool, u64, Vec<Value>)> = None;
    if let Ok(mut stmt) = conn.prepare("SELECT body FROM chats WHERE owner=?")
        && let Ok(rows) = stmt.query_map([owner.to_string()], |r| r.get::<_, String>(0))
    {
        for body in rows.flatten() {
            let Ok(chat) = serde_json::from_str::<Chat>(&body) else {
                continue;
            };
            if chat.commands.is_empty() {
                continue;
            }
            let same_cwd = chat.cwd == cwd;
            let slot = match chat.provider {
                AgentKind::Agy => &mut best_agy,
                AgentKind::Codex => &mut best_codex,
            };
            if slot.as_ref().is_none_or(|(prev_cwd, prev_at, _)| {
                (same_cwd, chat.updated) > (*prev_cwd, *prev_at)
            }) {
                *slot = Some((same_cwd, chat.updated, chat.commands));
            }
        }
    }
    let agy = best_agy.map(|(_, _, cmds)| cmds).unwrap_or_default();
    let codex = best_codex
        .map(|(_, _, cmds)| cmds)
        .unwrap_or_else(rpc::codex_builtin_commands);
    json!({"agy": agy, "codex": codex})
}

struct Prompt {
    text: String,
    attachments: Vec<PathBuf>,
}

impl Agents {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            running: Default::default(),
        }
    }

    pub(crate) fn handle(
        &self,
        owner: Uuid,
        root: Option<PathBuf>,
        action: AgentAction,
    ) -> Result<Value> {
        match action {
            AgentAction::Project { .. } => {
                let cwd = root.context("未选择项目")?;
                let mut cmd = crate::command_env::plain_command("git");
                cmd.args(["symbolic-ref", "--quiet", "--short", "HEAD"])
                    .current_dir(&cwd);
                let branch =
                    crate::command_env::output_with_timeout(&mut cmd, Duration::from_secs(3))
                        .ok()
                        .filter(|o| o.status.success())
                        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
                let commands = db(&self.path)
                    .map(|conn| cached_commands(&conn, owner, &cwd))
                    .unwrap_or_else(|_| json!({"agy": [], "codex": rpc::codex_builtin_commands()}));
                Ok(
                    json!({"branch":branch,"agy":crate::command_env::find_executable("agy").is_some(),
                    "codex":crate::command_env::find_executable("codex").is_some(),
                    "commands":commands}),
                )
            }
            AgentAction::List {} => {
                let conn = db(&self.path)?;
                let mut stmt = conn.prepare("SELECT summary FROM chats WHERE owner=?")?;
                // Release the SQLite read cursor before taking the runtime
                // lock. A concurrent turn completion needs the write lock.
                let rows = stmt.query_map([owner.to_string()], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut chats = Vec::with_capacity(rows.len());
                for row in rows {
                    let mut summary: Value = serde_json::from_str(&row)?;
                    let id = serde_json::from_value(summary["id"].clone())?;
                    if let Some(turn) = self.running.lock().get(&(owner, id)) {
                        summary["busy"] = json!(true);
                        summary["attention"] = json!(turn.lock().pending.is_some());
                    }
                    chats.push(summary);
                }
                Ok(json!({"chats":chats}))
            }
            AgentAction::Read { id, after } => {
                let active = self.running.lock().get(&(owner, id)).cloned();
                if let Some(turn) = active {
                    return Ok(turn.lock().snapshot(after));
                }
                let chat = load(&db(&self.path)?, (owner, id))?.context("找不到对话")?;
                Ok(chat.snapshot(after, false, None))
            }
            AgentAction::Cancel { id, message_id } => {
                let map = self.running.lock();
                let mut turn = map.get(&(owner, id)).context("任务已结束")?.lock();
                ensure!(turn.chat.messages.last() == Some(&message_id), "任务已变更");
                if !turn.stopping {
                    turn.control.try_send(Control::Cancel)?;
                    turn.stopping = true;
                    turn.pending = None;
                }
                Ok(json!({}))
            }
            AgentAction::Respond { id, token, option } => {
                let map = self.running.lock();
                let mut turn = map.get(&(owner, id)).context("任务已结束")?.lock();
                turn.respond(token, &option)?;
                Ok(json!({}))
            }
            AgentAction::Delete { id } => {
                let map = self.running.lock();
                ensure!(!map.contains_key(&(owner, id)), "请先停止任务");
                db(&self.path)?.execute(
                    "DELETE FROM chats WHERE owner=? AND id=?",
                    params![owner.to_string(), id.to_string()],
                )?;
                Ok(json!({}))
            }
            AgentAction::Send {
                id,
                project_id,
                provider,
                message_id,
                text,
                attachments,
                model,
                plan,
            } => {
                let cwd = root.context("未选择项目")?;
                ensure!(cwd.is_dir(), "找不到项目目录");
                ensure!(
                    !text.trim().is_empty() || !attachments.is_empty(),
                    "消息为空"
                );
                ensure!(
                    text.len() <= 65536
                        && attachments.len() <= 4
                        && attachments.iter().all(|file| file.as_os_str().len() < 4096),
                    "消息或附件过多"
                );
                ensure!(model.as_ref().is_none_or(|s| s.len() <= 256), "无效模型");
                let key = (owner, id);
                let mut map = self.running.lock();
                if let Some(active) = map.get(&key) {
                    ensure!(
                        active.lock().chat.messages.contains(&message_id),
                        "请等待当前任务完成"
                    );
                    return Ok(json!({"id":id}));
                }
                ensure!(map.len() < 16, "同时运行的任务过多");
                let conn = db(&self.path)?;
                let mut chat = load(&conn, key)?.unwrap_or_else(|| Chat {
                    id,
                    project_id,
                    cwd: cwd.clone(),
                    provider,
                    native_id: None,
                    model: None,
                    models: vec![],
                    commands: if provider == AgentKind::Codex {
                        rpc::codex_builtin_commands()
                    } else {
                        vec![]
                    },
                    skill_paths: HashMap::new(),
                    plan,
                    title: if text.trim().is_empty() {
                        "附件".into()
                    } else {
                        text.trim()
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .chars()
                            .take(60)
                            .collect()
                    },
                    updated: 0,
                    messages: vec![],
                    revision: 0,
                    items: vec![],
                });
                ensure!(
                    chat.project_id == project_id && chat.cwd == cwd && chat.provider == provider,
                    "对话的项目或 Agent 已变更，请新建对话"
                );
                if chat.messages.contains(&message_id) {
                    return Ok(json!({"id":id}));
                }
                ensure!(
                    serde_json::to_vec(&chat)?.len() < 4 * 1024 * 1024,
                    "对话已达到上限，请新建对话"
                );
                let prompt = Prompt { text, attachments };
                let mut display = prompt.text.clone();
                for path in &prompt.attachments {
                    display.push_str(&format!(
                        "\n📎 {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    ));
                }
                chat.push("user", display);
                chat.messages.push(message_id);
                chat.plan = plan;
                chat.model = model;
                chat.updated = unix_time_millis();
                save(&conn, owner, &chat)?;
                let (control, rx) = bounded(2);
                let live = Arc::new(Mutex::new(Turn {
                    chat,
                    control,
                    pending: None,
                    stopping: false,
                }));
                map.insert(key, live.clone());
                let running = self.running.clone();
                let spawn = std::thread::Builder::new()
                    .name("mobile-agent".into())
                    .spawn(move || {
                        let result = rpc::run(&live, rx, prompt);
                        let mut sessions = running.lock();
                        let mut turn = live.lock();
                        let stopped = turn.stopping;
                        turn.chat.finish(result, stopped);
                        if let Err(err) = save(&conn, owner, &turn.chat) {
                            eprintln!("mobile agent history write failed: {err}");
                        }
                        sessions.remove(&key);
                    });
                if let Err(err) = spawn {
                    map.remove(&key);
                    bail!("启动任务失败: {err}");
                }
                Ok(json!({"id":id}))
            }
        }
    }
}
