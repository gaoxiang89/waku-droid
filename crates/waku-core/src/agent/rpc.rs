//! One stdio client per active turn. RPC ids and permission responses never
//! come from the network. Only normalized, public content reaches the phone.
use super::wire::*;
use super::*;
use base64::Engine as _;
use crossbeam_channel::{Receiver, select};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Stdio};
use std::time::Instant;

struct Process {
    child: Child,
    #[cfg(windows)]
    _job: Option<crate::process_tree::KillOnCloseJob>,
}

impl Drop for Process {
    fn drop(&mut self) {
        #[cfg(unix)]
        crate::command_env::terminate_process_group_child(&mut self.child);
        #[cfg(windows)]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn start(provider: AgentKind, cwd: &Path) -> Result<Process> {
    let (name, arg) = match provider {
        AgentKind::Agy => ("agy", "acp"),
        AgentKind::Codex => ("codex", "app-server"),
    };
    let exe = crate::command_env::find_executable(name)
        .with_context(|| format!("未在此主机找到 {name}，请先安装并登录"))?;
    let mut cmd = crate::command_env::command(exe);
    cmd.arg(arg)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_remove(waku_protocol::DAEMON_ADDRESS_ENV)
        .env_remove(waku_protocol::DAEMON_TOKEN_ENV);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
    let child = crate::command_env::spawn(&mut cmd)?;
    Ok(Process {
        #[cfg(windows)]
        _job: crate::process_tree::KillOnCloseJob::adopt(child.id()).ok(),
        child,
    })
}

fn write(stdin: &mut impl Write, message: &Value) -> Result<()> {
    serde_json::to_writer(&mut *stdin, message)?;
    stdin.write_all(b"\n")?;
    stdin.flush()?;
    Ok(())
}

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn input(prompt: Prompt, agy: bool) -> Result<Vec<Value>> {
    let mut blocks = vec![];
    let mut message = prompt.text;
    let mut size = 0;
    for path in prompt.attachments {
        let dir = std::env::temp_dir().join("narel-paste").canonicalize()?;
        let file = path.canonicalize()?;
        let rel = file.strip_prefix(&dir).context("附件不在暂存目录")?;
        ensure!(
            rel.components().count() == 2
                && rel
                    .iter()
                    .next()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| Uuid::parse_str(s).is_ok())
                && file.is_file(),
            "无效附件"
        );
        size += file.metadata()?.len();
        ensure!(size <= 20 * 1024 * 1024, "附件总大小不能超过 20 MB");
        let Some(mime) = image_mime_type(&file) else {
            message.push_str(&format!("\n附件路径: {}", path.display()));
            continue;
        };
        blocks.push(if agy {
            let bytes = std::fs::read(file)?;
            json!({"type":"image","mimeType":mime,
                "data":base64::engine::general_purpose::STANDARD.encode(bytes)})
        } else {
            json!({"type":"localImage","path":path})
        });
    }
    if !message.is_empty() {
        blocks.insert(0, json!({"type":"text","text":message}));
    }
    Ok(blocks)
}

pub(super) fn run(live: &Live, controls: Receiver<Control>, prompt: Prompt) -> Result<()> {
    let (provider, cwd) = {
        let turn = live.lock();
        (turn.chat.provider, turn.chat.cwd.clone())
    };
    let blocks = input(prompt, provider == AgentKind::Agy)?;
    let mut process = start(provider, &cwd)?;
    let stdout = process.child.stdout.take().context("无法读取 Agent 输出")?;
    let stdin = process.child.stdin.take().context("无法写入 Agent 输入")?;
    exchange(live, controls, blocks, stdin, stdout)
}

fn exchange(
    live: &Live,
    controls: Receiver<Control>,
    input: Vec<Value>,
    mut stdin: impl Write,
    stdout: impl Read + Send + 'static,
) -> Result<()> {
    let (provider, cwd, native, model, plan) = {
        let turn = live.lock();
        let c = &turn.chat;
        (
            c.provider,
            c.cwd.clone(),
            c.native_id.clone(),
            c.model.clone(),
            c.plan,
        )
    };
    let agy = provider == AgentKind::Agy;
    let mut blocks = Some(input);
    let (tx, lines) = bounded(64);
    std::thread::Builder::new()
        .name("agent-stdout".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                if !matches!(
                    reader
                        .by_ref()
                        .take(16 * 1024 * 1024)
                        .read_until(b'\n', &mut line),
                    Ok(1..)
                ) || !line.ends_with(b"\n")
                    || tx.send(line).is_err()
                {
                    break;
                }
            }
        })?;
    let info = json!({"name":"narel","version":env!("CARGO_PKG_VERSION")});
    write(
        &mut stdin,
        &request(
            1,
            "initialize",
            if agy {
                json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":info})
            } else {
                json!({"clientInfo":info,"capabilities":{"experimentalApi":true}})
            },
        ),
    )?;

    let mut tried_resume = false;
    let mut session = String::new();
    let mut turn_id = String::new();
    let mut timeline = Timeline::default();
    let mut started = false;
    let mut compacting = false;
    let mut deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let line = select! {
            recv(controls) -> control => {
                match control? {
                    Control::Cancel => {
                        if started && agy {
                            let _=write(&mut stdin,&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}}));
                        } else if !turn_id.is_empty() {
                            let _=write(&mut stdin,&request(99,"turn/interrupt",json!({"threadId":session,"turnId":turn_id})));
                        }
                        return Ok(());
                    }
                    Control::Reply(_) => bail!("审批请求已失效"),
                }
            }
            recv(lines) -> line => line.context("Agent 已退出，请检查主机上的 CLI 版本和登录状态")?,
            default(deadline.saturating_duration_since(Instant::now())) => bail!("Agent 响应超时，请检查登录状态"),
        };
        let Ok(msg) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let method = text(&msg["method"]);
        let params = &msg["params"];
        let result = &msg["result"];
        if !method.is_empty() && msg.get("id").is_some() {
            if (!agy && !session.is_empty() && !matches_current_thread(params, Some(&session)))
                || (agy && !session.is_empty() && params["sessionId"].as_str().is_some_and(|id| id != session))
            {
                write(&mut stdin, &json!({"jsonrpc":"2.0","id":msg["id"],
                    "error":{"code":-32602,"message":"Unexpected session"}}))?;
                continue;
            }
            if let Some(approval) = approval(&msg) {
                // Backpressure concurrent requests until this answer arrives.
                live.lock().pending = Some(approval);
                match controls
                    .recv_timeout(Duration::from_secs(1800))
                    .context("等待审批超时")?
                {
                    Control::Cancel => return Ok(()),
                    Control::Reply(reply) => write(&mut stdin, &reply)?,
                }
                deadline = Instant::now() + Duration::from_secs(1800);
            } else {
                write(
                    &mut stdin,
                    &json!({"jsonrpc":"2.0","id":msg["id"],
                    "error":{"code":-32601,"message":"Unsupported client request"}}),
                )?;
            }
            continue;
        }
        if let Some(id) = msg["id"].as_u64() {
            if !msg["error"].is_null() {
                if matches!(id, 10 | 11) {
                    continue;
                }
                let message = text(&msg["error"]["message"]);
                if agy
                    && id == 2
                    && tried_resume
                    && (msg["error"]["code"] == -32601
                        || is_session_not_found_message(&message.to_ascii_lowercase()))
                {
                    tried_resume = false;
                    write(
                        &mut stdin,
                        &request(
                            2,
                            "session/load",
                            json!({"sessionId":native, "cwd":cwd,"mcpServers":[]}),
                        ),
                    )?;
                    continue;
                }
                bail!("Agent: {message}");
            }
            match id {
                1 if agy => {
                    ensure!(result["protocolVersion"] == 1, "不支持此 ACP 版本");
                    let mut args = json!({"cwd":cwd,"mcpServers":[]});
                    let method = if let Some(id) = &native {
                        args["sessionId"] = json!(id);
                        if result
                            .pointer("/agentCapabilities/sessionCapabilities/resume")
                            .is_some()
                        {
                            tried_resume = true;
                            "session/resume"
                        } else {
                            "session/load"
                        }
                    } else {
                        "session/new"
                    };
                    write(&mut stdin, &request(2, method, args))?;
                }
                1 => {
                    write(
                        &mut stdin,
                        &json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
                    )?;
                    write(&mut stdin, &request(10, "model/list", json!({})))?;
                    write(
                        &mut stdin,
                        &request(11, "skills/list", json!({"cwds": [cwd]})),
                    )?;
                    let mut args = json!({"cwd":cwd,"approvalPolicy":"on-request",
                        "sandbox":if plan {"read-only"} else {"workspace-write"}});
                    if let Some(model) = &model {
                        args["model"] = json!(model);
                    }
                    let method = if let Some(id) = &native {
                        args["threadId"] = json!(id);
                        args["excludeTurns"] = json!(true);
                        "thread/resume"
                    } else {
                        "thread/start"
                    };
                    write(&mut stdin, &request(2, method, args))?;
                }
                10 => live.lock().chat.models = models(&result["data"]),
                11 => {
                    let (commands, skill_paths) = codex_commands(result, &cwd);
                    let mut turn = live.lock();
                    turn.chat.commands = commands;
                    turn.chat.skill_paths = skill_paths;
                }
                2 => {
                    session = if agy {
                        result["sessionId"].as_str().or(native.as_deref())
                    } else {
                        result["thread"]["id"].as_str()
                    }
                    .context("未收到 Agent 会话 ID")?
                    .to_owned();
                    ensure!(
                        native.as_ref().is_none_or(|id| id == &session),
                        "Agent 未能恢复原对话"
                    );
                    {
                        let mut turn = live.lock();
                        turn.chat.native_id = Some(session.clone());
                        if agy {
                            turn.chat.models = models(&result["models"]["availableModels"]);
                        }
                    }
                    if agy {
                        let mode = if plan { "plan" } else { "default" };
                        if result["modes"]["currentModeId"] != mode {
                            write(
                                &mut stdin,
                                &request(
                                    3,
                                    "session/set_mode",
                                    json!({"sessionId":session,"modeId":mode}),
                                ),
                            )?;
                            continue;
                        }
                    }
                }
                3 | 4 => {}
                5 if agy => {
                    if let Some(reason) = result["stopReason"].as_str()
                        && reason != "end_turn"
                        && reason != "cancelled"
                    {
                        live.lock().chat.push("notice", reason);
                    }
                    return Ok(());
                }
                5 => turn_id = text(&result["turn"]["id"]).to_owned(),
                _ => {}
            }
            if matches!(id, 2 | 3)
                && agy
                && let Some(model) = &model
            {
                write(
                    &mut stdin,
                    &request(
                        4,
                        "session/set_model",
                        json!({"sessionId":session,"modelId":model}),
                    ),
                )?;
                continue;
            }
            if matches!(id, 2..=4) && !started {
                let input = blocks.take().context("重复提交")?;
                let call = if agy {
                    request(
                        5,
                        "session/prompt",
                        json!({"sessionId":session,"prompt":input}),
                    )
                } else {
                    let skill_paths = live.lock().chat.skill_paths.clone();
                    let (req, is_compact) = codex_turn_request(&session, plan, input, &skill_paths);
                    compacting = is_compact;
                    req
                };
                write(&mut stdin, &call)?;
                started = true;
                deadline = Instant::now() + Duration::from_secs(1800);
            }
            continue;
        }
        if agy
            && method == "session/update"
            && (session.is_empty() || params["sessionId"] == session)
            && params["update"]["sessionUpdate"] == "available_commands_update"
        {
            live.lock().chat.commands = acp_commands(&params["update"]);
            continue;
        }
        if !started {
            continue;
        } // ACP load may replay the entire conversation.
        if agy {
            if method == "session/update" && params["sessionId"] == session {
                timeline.acp(&mut live.lock().chat, &params["update"])?;
            }
        } else if matches_current_thread(params, Some(&session)) {
            if method == "turn/started" {
                turn_id = text(&params["turn"]["id"]).to_owned();
            } else if method == "turn/completed" {
                let turn = &params["turn"];
                if !turn_id.is_empty() && turn["id"].as_str().is_some_and(|id| id != turn_id) {
                    continue;
                }
                if turn["status"] == "failed" {
                    bail!("{}", text(&turn["error"]["message"]));
                }
                if turn["status"] == "interrupted" {
                    live.lock().chat.push("notice", "已停止");
                } else if compacting
                    && timeline.message.is_none()
                    && timeline.codex_messages.is_empty()
                    && timeline.tools.is_empty()
                {
                    live.lock().chat.push("notice", "已完成上下文压缩");
                }
                return Ok(());
            } else {
                timeline.codex(&mut live.lock().chat, method, params)?;
            }
        }
    }
}

fn models(values: &Value) -> Vec<Value> {
    values
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let id = v["modelId"].as_str().or(v["id"].as_str())?;
            let name = v["name"]
                .as_str()
                .or(v["displayName"].as_str())
                .unwrap_or(id);
            Some(json!({"id":id,"name":name}))
        })
        .take(100)
        .collect()
}

pub(super) fn codex_builtin_commands() -> Vec<Value> {
    vec![
        json!({
            "name": "compact",
            "description": "压缩当前对话上下文",
            "hint": "",
            "scope": "builtin",
        }),
        json!({
            "name": "review",
            "description": "审查代码改动（留空则审查未提交变更）",
            "hint": "[审查重点或要求]",
            "scope": "builtin",
        }),
    ]
}

fn acp_commands(update: &Value) -> Vec<Value> {
    let mut seen = std::collections::HashSet::new();
    update["availableCommands"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|cmd| {
            let name = cmd["name"].as_str()?.trim().trim_start_matches('/');
            if name.is_empty()
                || name.len() > 128
                || name.chars().any(char::is_whitespace)
                || !seen.insert(name.to_ascii_lowercase())
            {
                return None;
            }
            let description: String = cmd["description"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .chars()
                .take(300)
                .collect();
            let hint: String = cmd
                .pointer("/input/hint")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .chars()
                .take(120)
                .collect();
            Some(json!({
                "name": name,
                "description": description,
                "hint": hint,
                "scope": "builtin",
            }))
        })
        .take(200)
        .collect()
}

fn codex_commands(result: &Value, cwd: &Path) -> (Vec<Value>, HashMap<String, String>) {
    let mut commands = codex_builtin_commands();
    let mut seen: std::collections::HashSet<String> = commands
        .iter()
        .filter_map(|c| c["name"].as_str().map(str::to_ascii_lowercase))
        .collect();
    let mut skill_paths = HashMap::new();
    let data = result["data"].as_array();
    let cwd_text = cwd.to_string_lossy();
    let entries = data.into_iter().flatten();
    let matching = entries.clone().find(|entry| {
        entry["cwd"]
            .as_str()
            .is_some_and(|p| Path::new(p) == cwd || p == cwd_text.as_ref())
    });
    let skills: Vec<&Value> = if let Some(entry) = matching {
        entry["skills"]
            .as_array()
            .into_iter()
            .flatten()
            .collect()
    } else {
        entries
            .flat_map(|entry| entry["skills"].as_array().into_iter().flatten())
            .collect()
    };
    for skill in skills {
        if skill["enabled"].as_bool() == Some(false) {
            continue;
        }
        let Some(name) = skill["name"]
            .as_str()
            .map(|s| s.trim().trim_start_matches('/').trim_start_matches('$'))
            .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_whitespace))
        else {
            continue;
        };
        if let Some(path) = skill["path"].as_str().filter(|p| !p.trim().is_empty()) {
            skill_paths.insert(name.to_ascii_lowercase(), path.to_owned());
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            continue;
        }
        let description: String = skill["shortDescription"]
            .as_str()
            .or_else(|| {
                skill
                    .pointer("/interface/shortDescription")
                    .and_then(Value::as_str)
            })
            .or_else(|| skill["description"].as_str())
            .unwrap_or_default()
            .trim()
            .chars()
            .take(300)
            .collect();
        commands.push(json!({
            "name": name,
            "description": description,
            "hint": "",
            "scope": "skill",
        }));
        if commands.len() >= 200 {
            break;
        }
    }
    (commands, skill_paths)
}

fn parse_prefixed_command(text: &str) -> Option<(char, &str, &str)> {
    let trimmed = text.trim();
    let prefix = trimmed.chars().next().filter(|c| matches!(c, '/' | '$'))?;
    let rest = &trimmed[prefix.len_utf8()..];
    let split = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let name = &rest[..split];
    if name.is_empty() {
        return None;
    }
    Some((prefix, name, rest[split..].trim()))
}

fn codex_turn_request(
    session: &str,
    plan: bool,
    mut input: Vec<Value>,
    skill_paths: &HashMap<String, String>,
) -> (Value, bool) {
    let text_only = input.len() == 1 && input[0]["type"] == "text";
    let parsed = input
        .first()
        .filter(|item| item["type"] == "text")
        .and_then(|item| item["text"].as_str())
        .and_then(parse_prefixed_command)
        .map(|(prefix, name, args)| (prefix, name.to_owned(), args.to_owned()));
    if let Some((prefix, name, args)) = parsed {
        let lower = name.to_ascii_lowercase();
        if prefix == '/' && text_only && lower == "compact" && args.is_empty() {
            return (
                request(5, "thread/compact/start", json!({"threadId": session})),
                true,
            );
        }
        if prefix == '/' && text_only && lower == "review" {
            let target = if args.is_empty() {
                json!({"type": "uncommittedChanges"})
            } else {
                json!({"type": "custom", "instructions": args})
            };
            return (
                request(
                    5,
                    "review/start",
                    json!({"threadId": session, "target": target}),
                ),
                false,
            );
        }
        if let Some(path) = skill_paths.get(&lower) {
            let rewritten = if args.is_empty() {
                format!("${name}")
            } else {
                format!("${name} {args}")
            };
            input[0]["text"] = json!(rewritten);
            input.push(json!({"type": "skill", "name": name, "path": path}));
        }
    }
    (
        request(
            5,
            "turn/start",
            json!({
                "threadId": session,
                "input": input,
                "approvalPolicy": "on-request",
                "approvalsReviewer": "user",
                "sandboxPolicy": {"type": if plan { "readOnly" } else { "workspaceWrite" }}
            }),
        ),
        false,
    )
}

fn approval(msg: &Value) -> Option<Approval> {
    let p = &msg["params"];
    let method = text(&msg["method"]);
    let reply = |result: Value| json!({"jsonrpc":"2.0","id":msg["id"],"result":result});
    let mut choices = vec![];
    let description = match method {
        "session/request_permission" => {
            let mut ids = std::collections::HashSet::new();
            let mut warnings = Vec::new();
            for option in p["options"].as_array()? {
                let Some(id) = option["optionId"].as_str() else {
                    continue;
                };
                if id.trim().is_empty() || !ids.insert(id) {
                    return None;
                }
                let mut label = text(&option["name"]).trim();
                if label.is_empty() {
                    label = id;
                }
                if let Some(warning) = option["_meta"]["agy.security.warning"]
                    .as_object()
                    .and_then(|w| w.get("message").or_else(|| w.get("title")))
                    .and_then(Value::as_str)
                {
                    warnings.push(format!("{label}: {warning}"));
                }
                choices.push((
                    label.to_string(),
                    reply(json!({"outcome":{"outcome":"selected","optionId":id}})),
                ));
            }
            choices.push((
                "取消".into(),
                reply(json!({"outcome":{"outcome":"cancelled"}})),
            ));
            let tool = &p["toolCall"];
            let detail = tool
                .pointer("/rawInput/command")
                .or(tool.pointer("/rawInput/path"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let mut lines = vec![text(&tool["title"]).to_owned(), detail.to_owned()];
            if let Some(reason) = permission_reason(p) {
                lines.push(reason);
            }
            lines.extend(warnings);
            lines.retain(|s| !s.is_empty());
            lines.join("\n")
        }
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            for (label, decision) in [
                ("允许一次", "accept"),
                ("拒绝", "decline"),
                ("取消任务", "cancel"),
            ] {
                if p["availableDecisions"]
                    .as_array()
                    .is_none_or(|list| list.iter().any(|d| d == decision))
                {
                    choices.push((label.into(), reply(json!({"decision":decision}))));
                }
            }
            let kind = if method.contains("fileChange") {
                "请求修改文件"
            } else {
                "请求执行命令"
            };
            format!(
                "{}\n{}\n{}\n{}",
                kind,
                text(&p["reason"]),
                text(&p["command"]),
                p["grantRoot"].as_str().unwrap_or(text(&p["cwd"]))
            )
        }
        "item/permissions/requestApproval" => {
            choices.push((
                "本轮允许".into(),
                reply(json!({"permissions":p["permissions"],"scope":"turn"})),
            ));
            choices.push((
                "拒绝".into(),
                reply(json!({"permissions":{},"scope":"turn"})),
            ));
            format!("{}\n{}", text(&p["reason"]), p["permissions"])
        }
        _ => return None,
    };
    if choices.is_empty() || description.len() > 65536 {
        return None;
    }
    Some(Approval {
        token: Uuid::new_v4(),
        description: description.trim().to_string(),
        choices,
    })
}

#[derive(Default)]
struct Timeline {
    tools: HashMap<String, usize>,
    message: Option<usize>,
    codex_messages: HashMap<String, usize>,
    bytes: usize,
}

impl Timeline {
    fn account(&mut self, size: usize) -> Result<()> {
        self.bytes += size + 32;
        ensure!(self.bytes <= 1024 * 1024, "本轮输出过长，已停止");
        Ok(())
    }

    fn assistant(&mut self, chat: &mut Chat, id: &str, chunk: &str, complete: bool) -> Result<()> {
        if chunk.is_empty() {
            return Ok(());
        }
        self.account(chunk.len())?;
        let index = if id.is_empty() {
            *self
                .message
                .get_or_insert_with(|| chat.push("assistant", ""))
        } else {
            *self
                .codex_messages
                .entry(id.to_owned())
                .or_insert_with(|| chat.push("assistant", ""))
        };
        let row = chat.edit(index);
        if complete {
            row.text.clear();
        }
        row.text.push_str(chunk);
        Ok(())
    }

    fn tool(
        &mut self,
        chat: &mut Chat,
        id: &str,
        title: &str,
        status: &str,
        detail: &str,
    ) -> Result<()> {
        self.account(title.len() + detail.len().min(8192))?;
        if !self.tools.contains_key(id) {
            self.message = None;
        }
        let index = *self
            .tools
            .entry(id.to_string())
            .or_insert_with(|| chat.push("tool", "工具调用"));
        let row = chat.edit(index);
        if !title.is_empty() {
            row.text = title.chars().take(1024).collect();
        }
        if !status.is_empty() || row.status.is_empty() {
            row.status = match status {
                "completed" => "done",
                "failed" | "declined" => "failed",
                "cancelled" | "interrupted" => "stopped",
                _ => "running",
            }
            .to_string();
        }
        if !detail.is_empty() {
            row.detail = detail.chars().take(8192).collect();
        }
        Ok(())
    }

    fn acp(&mut self, chat: &mut Chat, update: &Value) -> Result<()> {
        match text(&update["sessionUpdate"]) {
            "agent_message_chunk" if update["content"]["type"] == "text" => {
                self.assistant(chat, "", text(&update["content"]["text"]), false)?
            }
            "tool_call" | "tool_call_update" => {
                let detail = update["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part.pointer("/content/text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n");
                let raw = &update["rawInput"];
                let title = text(&update["title"]);
                let canonical = antigravity_canonical_tool_name(text(&raw["tool_name"]))
                    .or_else(|| antigravity_canonical_tool_name(title));
                let title = match canonical {
                    Some("invoke_subagent") => "Subagent",
                    Some("exit_plan_mode") => "请求确认计划",
                    Some(name) if title.is_empty() => name,
                    _ if update["kind"] == "execute" => raw["command"].as_str().unwrap_or(title),
                    _ => title,
                };
                self.tool(
                    chat,
                    text(&update["toolCallId"]),
                    title,
                    text(&update["status"]),
                    &detail,
                )?;
            }
            _ => {}
        }
        Ok(())
    }

    fn codex(&mut self, chat: &mut Chat, method: &str, p: &Value) -> Result<()> {
        match method {
            "item/agentMessage/delta" => {
                self.assistant(chat, text(&p["itemId"]), text(&p["delta"]), false)?
            }
            "item/started" | "item/completed" => {
                let i = &p["item"];
                let id = text(&i["id"]);
                let done = method == "item/completed";
                let title = match text(&i["type"]) {
                    "agentMessage" if done => {
                        return self.assistant(chat, id, text(&i["text"]), true);
                    }
                    "exitedReviewMode" if done && !text(&i["review"]).trim().is_empty() => {
                        return self.assistant(chat, id, text(&i["review"]), true);
                    }
                    "contextCompaction" => "压缩上下文".to_string(),
                    "enteredReviewMode" => "代码审查".to_string(),
                    "commandExecution" => text(&i["command"]).to_string(),
                    "collabAgentToolCall" | "collabToolCall" => {
                        format!("子任务 · {}", text(&i["tool"]))
                    }
                    "fileChange" => {
                        let paths = i["changes"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|c| c["path"].as_str())
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!("修改文件 {paths}")
                    }
                    "mcpToolCall" | "dynamicToolCall" => {
                        format!("{} {}", text(&i["server"]), text(&i["tool"]))
                    }
                    "webSearch" => format!("搜索 {}", text(&i["query"])),
                    _ => return Ok(()),
                };
                let status =
                    i["status"]
                        .as_str()
                        .unwrap_or(if done { "completed" } else { "inProgress" });
                self.tool(chat, id, &title, status, text(&i["aggregatedOutput"]))?;
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat() -> Chat {
        Chat {
            id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            cwd: std::env::temp_dir(),
            provider: AgentKind::Codex,
            native_id: Some("thread-1".into()),
            model: None,
            models: vec![],
            commands: vec![],
            skill_paths: HashMap::new(),
            plan: false,
            title: "对话".into(),
            updated: 0,
            messages: vec![Uuid::new_v4()],
            revision: 0,
            items: vec![],
        }
    }

    #[test]
    fn acp_falls_back_to_load_without_repeating_transcript_or_prompt() {
        let stream = [
            json!({"id":1,"result":{"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"resume":{}}}}}),
            json!({"id":2,"error":{"code":-32601,"message":"method not found"}}),
            json!({"method":"session/update","params":{"sessionId":"thread-1","update":{
                "sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"old"}}}}),
            json!({"id":2,"result":{"modes":{"currentModeId":"default"},"models":{"availableModels":[{"modelId":"m","name":"Model"}]}}}),
            json!({"method":"session/update","params":{"sessionId":"thread-1","update":{
                "sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"new"}}}}),
            json!({"id":5,"result":{"stopReason":"end_turn"}}),
        ];
        let (calls, live) = run_mock(AgentKind::Agy, &stream);
        let methods = calls.iter().map(|v| text(&v["method"])).collect::<Vec<_>>();
        assert_eq!(
            methods,
            [
                "initialize",
                "session/resume",
                "session/load",
                "session/prompt"
            ]
        );
        assert_eq!(live.lock().chat.items.len(), 1);
        assert_eq!(live.lock().chat.items[0].text, "new");
        assert_eq!(live.lock().chat.models[0]["id"], "m");
    }

    #[test]
    fn codex_exchange_filters_other_threads_and_preserves_one_turn() {
        let stream = [
            json!({"id":1,"result":{}}),
            json!({"id":10,"result":{"data":[{"id":"test","displayName":"Test"}]}}),
            json!({"id":2,"result":{"thread":{"id":"thread-1"}}}),
            json!({"id":5,"result":{"turn":{"id":"turn-1"}}}),
            json!({"method":"turn/completed","params":{"turn":{"threadId":"other","status":"failed"}}}),
            json!({"method":"item/agentMessage/delta","params":{"threadId":"thread-1","itemId":"m","delta":"hi"}}),
            json!({"method":"item/started","params":{"threadId":"thread-1","item":{"id":"tool","type":"commandExecution","command":"pwd"}}}),
            json!({"method":"item/completed","params":{"threadId":"thread-1","item":{"id":"m","type":"agentMessage","text":"hi there"}}}),
            json!({"method":"turn/completed","params":{"threadId":"thread-1","turn":{"id":"turn-1","status":"completed"}}}),
        ];
        let (calls, live) = run_mock(AgentKind::Codex, &stream);
        let turn = calls.last().unwrap();
        assert_eq!(turn["method"], "turn/start");
        assert_eq!(turn["params"]["threadId"], "thread-1");
        assert_eq!(turn["params"]["approvalsReviewer"], "user");
        let guard = live.lock();
        assert_eq!(guard.chat.items.len(), 2);
        assert_eq!(guard.chat.items[0].text, "hi there");
        assert_eq!(guard.chat.items[1].text, "pwd");
    }

    fn run_mock_with(provider: AgentKind, prompt_text: &str, stream: &[Value]) -> (Vec<Value>, Live) {
        let (control, rx) = bounded(2);
        let live = Arc::new(Mutex::new(Turn {
            chat: Chat { provider, ..chat() },
            control,
            pending: None,
            stopping: false,
        }));
        let lines = stream.iter().map(|v| format!("{v}\n")).collect::<String>();
        let mut out = Vec::new();
        exchange(
            &live,
            rx,
            vec![json!({"type":"text","text":prompt_text})],
            &mut out,
            std::io::Cursor::new(lines.into_bytes()),
        )
        .unwrap();
        let calls = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        (calls, live)
    }

    fn run_mock(provider: AgentKind, stream: &[Value]) -> (Vec<Value>, Live) {
        run_mock_with(provider, "hello", stream)
    }

    #[test]
    fn public_content_stays_ordered_and_updates_do_not_append_duplicate_rows() {
        let mut c = chat();
        let mut t = Timeline::default();
        t.acp(&mut c,&json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"private"}})).unwrap();
        for text in ["你", "好"] {
            t.acp(&mut c,&json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}})).unwrap();
        }
        t.acp(
            &mut c,
            &json!({"sessionUpdate":"tool_call","toolCallId":"tool","title":"读取文件"}),
        )
        .unwrap();
        let after = c.revision;
        t.acp(
            &mut c,
            &json!({"sessionUpdate":"tool_call_update","toolCallId":"tool","status":"completed",
            "content":[{"type":"content","content":{"type":"text","text":"result"}}]}),
        )
        .unwrap();
        t.codex(
            &mut c,
            "item/agentMessage/delta",
            &json!({"itemId":"msg","delta":"a"}),
        )
        .unwrap();
        t.codex(
            &mut c,
            "item/completed",
            &json!({"item":{"id":"msg","type":"agentMessage","text":"answer"}}),
        )
        .unwrap();
        assert_eq!(c.items.len(), 3);
        assert_eq!(c.items[0].text, "你好");
        let snapshot = c.snapshot(Some(after), true, None);
        assert_eq!(snapshot["items"][0]["index"], 1);
        assert_eq!(snapshot["items"][0]["text"], "读取文件");
        assert_eq!(snapshot["items"][0]["detail"], "result");
        assert_eq!(snapshot["items"][1]["text"], "answer");
        assert!(!snapshot.to_string().contains("private"));
        assert_eq!(
            c.snapshot(Some(c.revision), false, None)["items"],
            json!([])
        );
    }

    #[test]
    fn approvals_are_scoped_single_use_and_never_accept_arbitrary_payloads() {
        let ask = approval(
            &json!({"id":13,"method":"session/request_permission","params":{
            "toolCall":{"title":"test"},"options":[{"optionId":"accept_once","name":"Allow"}]}}),
        )
        .unwrap();
        let (control, rx) = bounded(2);
        let token = ask.token;
        let mut turn = Turn {
            chat: chat(),
            pending: Some(ask),
            control,
            stopping: false,
        };
        assert!(turn.respond(Uuid::new_v4(), "0").is_err());
        assert!(turn.respond(token, "3").is_err());
        turn.respond(token, "0").unwrap();
        assert!(turn.respond(token, "0").is_err());
        let Control::Reply(reply) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(reply["id"], 13);
        assert_eq!(reply["result"]["outcome"]["optionId"], "accept_once");
        let ask = approval(
            &json!({"id":"req","method":"item/commandExecution/requestApproval",
            "params":{"command":"git diff","availableDecisions":["decline","accept"]}}),
        )
        .unwrap();
        assert_eq!(ask.choices.len(), 2);
        assert_eq!(ask.choices[1].1["result"]["decision"], "decline");
        assert!(approval(&json!({"method":"unknown"})).is_none());
    }

    #[test]
    fn history_is_device_scoped_and_retries_never_restart_an_accepted_turn() {
        let owner = Uuid::new_v4();
        let mut c = chat();
        c.push("user", "hello");
        let dir = std::env::temp_dir().join(format!("narel-chat-{}", c.id));
        let path = dir.join("chats.db");
        save(&db(&path).unwrap(), owner, &c).unwrap();
        let agents = Agents::new(path.clone());
        let read = AgentAction::Read {
            id: c.id,
            after: None,
        };
        assert!(agents.handle(Uuid::new_v4(), None, read.clone()).is_err());
        let send = AgentAction::Send {
            id: c.id,
            project_id: c.project_id,
            message_id: c.messages[0],
            provider: c.provider,
            text: "hello".into(),
            attachments: vec![],
            model: None,
            plan: false,
        };
        assert!(agents.handle(owner, Some(c.cwd.clone()), send).is_ok());
        assert!(agents.running.lock().is_empty());
        let snapshot = agents.handle(owner, None, read.clone()).unwrap();
        assert_eq!(snapshot["items"].as_array().unwrap().len(), 1);
        assert!(snapshot["chat"].get("nativeId").is_none());
        agents
            .handle(owner, None, AgentAction::Delete { id: c.id })
            .unwrap();
        assert!(agents.handle(owner, None, read).is_err());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn arbitrary_host_paths_are_not_agent_attachments() {
        let result = input(
            Prompt {
                text: "".into(),
                attachments: vec![std::env::current_exe().unwrap()],
            },
            true,
        );
        assert!(result.is_err());
    }

    #[test]
    fn acp_captures_available_commands_update_before_prompt() {
        let stream = [
            json!({"id":1,"result":{"protocolVersion":1}}),
            json!({"method":"session/update","params":{"sessionId":"thread-1","update":{
                "sessionUpdate":"available_commands_update",
                "availableCommands":[
                    {"name":" /plan ","description":"  Plan first ","input":{"hint":"<task>"}},
                    {"name":"PLAN","description":"duplicate"},
                    {"name":"bad name","description":"invalid"},
                    {"name":"/compact","description":"Compact context"}
                ]
            }}}),
            json!({"id":2,"result":{"modes":{"currentModeId":"default"}}}),
            json!({"id":5,"result":{"stopReason":"end_turn"}}),
        ];
        let (calls, live) = run_mock_with(AgentKind::Agy, "/plan ship it", &stream);
        assert_eq!(calls.last().unwrap()["method"], "session/prompt");
        assert_eq!(
            calls.last().unwrap()["params"]["prompt"][0]["text"],
            "/plan ship it"
        );
        let snap = live.lock().snapshot(None);
        let cmds = snap["commands"].as_array().unwrap();
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0]["name"], "plan");
        assert_eq!(cmds[0]["description"], "Plan first");
        assert_eq!(cmds[0]["hint"], "<task>");
        assert_eq!(cmds[1]["name"], "compact");
    }

    #[test]
    fn codex_discovers_skills_and_routes_compact_review_and_skills() {
        let cwd = std::env::temp_dir().to_string_lossy().into_owned();
        let skills_msg = json!({"id":11,"result":{"data":[{"cwd":cwd,"skills":[
            {"name":"deploy-check","shortDescription":"Check deploy","path":"/host/secret/SKILL.md","enabled":true},
            {"name":"disabled-skill","description":"skip","path":"/host/disabled/SKILL.md","enabled":false}
        ]}]}});
        let base_stream = |extra: &[Value]| {
            let mut v = vec![
                json!({"id":1,"result":{}}),
                skills_msg.clone(),
                json!({"id":2,"result":{"thread":{"id":"thread-1"}}}),
            ];
            v.extend_from_slice(extra);
            v
        };

        // 1. /compact -> thread/compact/start
        let (calls, live) = run_mock_with(
            AgentKind::Codex,
            "/compact",
            &base_stream(&[
                json!({"id":5,"result":{}}),
                json!({"method":"turn/started","params":{"threadId":"thread-1","turn":{"id":"t1"}}}),
                json!({"method":"turn/completed","params":{"threadId":"thread-1","turn":{"id":"t1","status":"completed"}}}),
            ]),
        );
        assert_eq!(calls.last().unwrap()["method"], "thread/compact/start");
        let snap = live.lock().snapshot(None);
        assert!(!snap.to_string().contains("/host/secret/SKILL.md"));
        let cmds = snap["commands"].as_array().unwrap();
        assert_eq!(
            cmds.iter().map(|c| c["name"].as_str().unwrap()).collect::<Vec<_>>(),
            vec!["compact", "review", "deploy-check"]
        );
        assert_eq!(live.lock().chat.items.last().unwrap().text, "已完成上下文压缩");

        // 2. /review <instructions> -> review/start + exitedReviewMode output
        let (calls, live) = run_mock_with(
            AgentKind::Codex,
            "/review check auth",
            &base_stream(&[
                json!({"id":5,"result":{"turn":{"id":"t2"},"reviewThreadId":"thread-1"}}),
                json!({"method":"item/completed","params":{"threadId":"thread-1","item":{"id":"rev","type":"exitedReviewMode","review":"Looks solid"}}}),
                json!({"method":"turn/completed","params":{"threadId":"thread-1","turn":{"id":"t2","status":"completed"}}}),
            ]),
        );
        assert_eq!(calls.last().unwrap()["method"], "review/start");
        assert_eq!(
            calls.last().unwrap()["params"]["target"],
            json!({"type":"custom","instructions":"check auth"})
        );
        assert_eq!(live.lock().chat.items.last().unwrap().text, "Looks solid");

        // 3. /deploy-check -> turn/start with SkillUserInput
        let (calls, _) = run_mock_with(
            AgentKind::Codex,
            "/deploy-check staging",
            &base_stream(&[
                json!({"id":5,"result":{"turn":{"id":"t3"}}}),
                json!({"method":"turn/completed","params":{"threadId":"thread-1","turn":{"id":"t3","status":"completed"}}}),
            ]),
        );
        let turn_call = calls.last().unwrap();
        assert_eq!(turn_call["method"], "turn/start");
        assert_eq!(turn_call["params"]["input"][0]["text"], "$deploy-check staging");
        assert_eq!(
            turn_call["params"]["input"][1],
            json!({"type":"skill","name":"deploy-check","path":"/host/secret/SKILL.md"})
        );
    }

    #[test]
    fn project_action_returns_cached_commands_without_leaking_paths() {
        let owner = Uuid::new_v4();
        let mut c = chat();
        c.provider = AgentKind::Agy;
        c.updated = 100;
        c.commands = vec![json!({"name":"plan","description":"Plan","hint":"","scope":"builtin"})];
        c.skill_paths.insert("secret".into(), "/private/path".into());
        let dir = std::env::temp_dir().join(format!("narel-cmd-cache-{}", c.id));
        let path = dir.join("chats.db");
        save(&db(&path).unwrap(), owner, &c).unwrap();
        let agents = Agents::new(path.clone());
        let res = agents
            .handle(
                owner,
                Some(c.cwd.clone()),
                AgentAction::Project {
                    project_id: c.project_id,
                },
            )
            .unwrap();
        assert_eq!(res["commands"]["agy"][0]["name"], "plan");
        assert_eq!(res["commands"]["codex"][0]["name"], "compact");
        assert!(!res.to_string().contains("/private/path"));
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
