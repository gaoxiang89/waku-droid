use super::*;
use waku_client::workspace::{TextFileEncoding, text_fingerprint};

pub(in crate::app) struct SaveConflict {
    disk: String,
    encoding: TextFileEncoding,
}

impl SaveConflict {
    pub(super) fn read(
        workspace: &waku_client::WorkspaceClient,
        root: PathBuf,
        relative_path: PathBuf,
    ) -> anyhow::Result<Self> {
        match workspace.request(waku_client::WorkspaceOperation::ReadTextFile {
            root,
            relative_path,
        })? {
            waku_client::WorkspaceResult::TextFile { content, encoding } => Ok(Self {
                disk: content,
                encoding,
            }),
            _ => anyhow::bail!("the daemon returned an invalid text response"),
        }
    }
}

fn first_difference(local: &str, disk: &str) -> (usize, String, String) {
    let mut left = local.split_inclusive('\n');
    let mut right = disk.split_inclusive('\n');
    let excerpt = |line: Option<&str>| {
        let mut chars = line.unwrap_or("").chars().flat_map(char::escape_debug);
        let mut text: String = chars.by_ref().take(160).collect();
        if chars.next().is_some() {
            text.push('…');
        }
        text
    };
    let mut number = 1;
    loop {
        let (a, b) = (left.next(), right.next());
        if a != b || a.is_none() {
            return (number, excerpt(a), excerpt(b));
        }
        number += 1;
    }
}

impl Waku {
    pub(super) fn review_save_conflict(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.right_panel_file_editors.get(&path) else {
            return;
        };
        let Some(conflict) = &editor.conflict else {
            return;
        };
        let id = editor.state.entity_id();
        let epoch = editor.read_epoch;
        let content = editor.state.read(cx).content_shared();
        let (line, mine, disk) = first_difference(&content, &conflict.disk);
        let detail = tr!(
            "files.conflict_detail",
            line = line,
            mine = mine,
            disk = disk
        );
        let choice = window.prompt(
            gpui::PromptLevel::Warning,
            &tr!("files.save_conflict", path = path),
            Some(&detail),
            &[
                gpui::PromptButton::Cancel(tr!("files.keep_editing").into()),
                gpui::PromptButton::Other(tr!("files.discard_reload").into()),
                gpui::PromptButton::Other(tr!("files.confirm_overwrite").into()),
            ],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let Ok(answer @ (1 | 2)) = choice.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let Some(editor) = this.right_panel_file_editors.get_mut(&path) else {
                    return;
                };
                if editor.state.entity_id() != id
                    || editor.read_epoch != epoch
                    || editor.state.read(cx).content() != content.as_ref()
                {
                    return;
                }
                let Some(conflict) = editor.conflict.as_ref() else {
                    return;
                };
                if answer == 2 {
                    let expected = text_fingerprint(&conflict.disk);
                    this.save_file_checked(path, expected, cx);
                } else {
                    let Some(conflict) = editor.conflict.take() else {
                        return;
                    };
                    editor.disk_content = conflict.disk;
                    editor.encoding = conflict.encoding;
                    editor.dirty = false;
                    editor.state.update(cx, |input, cx| {
                        input.set_content(editor.disk_content.clone(), cx)
                    });
                    this.reload_right_panel_file_if_clean(&path, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflict_preview_locates_changed_or_missing_lines() {
        assert_eq!(
            first_difference("a\n你好", "a\n界"),
            (2, "你好".into(), "界".into())
        );
        assert_eq!(first_difference("x\n", "x\ny"), (2, "".into(), "y".into()));
        assert_eq!(first_difference("x\n", "x").0, 1);
    }
}
