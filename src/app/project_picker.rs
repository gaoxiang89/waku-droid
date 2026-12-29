use super::*;

const PROJECT_MENU: &str = "workspace-project";

impl Waku {
    pub(super) fn project_picker_handle(&self, cx: &mut Context<Self>) -> ContextMenuHandle {
        let weak = cx.entity().downgrade();
        self.menu_handle_with(PROJECT_MENU, cx, move |open, window, cx| {
            let _ = weak.update(cx, |this, cx| {
                if !open {
                    this.focus_primary_workspace(window, cx);
                }
                cx.notify();
            });
        })
    }

    pub(super) fn render_project_picker<E>(
        &mut self,
        trigger: E,
        handle: &ContextMenuHandle,
        cx: &mut Context<Self>,
    ) -> AnyElement
    where
        E: gpui::ParentElement + gpui::Styled + gpui::InteractiveElement + IntoElement + 'static,
    {
        let weak = cx.entity().downgrade();
        dropdown_menu(
            trigger,
            PROJECT_MENU,
            handle,
            MenuAlign::AboveLeft,
            move |cx| {
                let Some(entity) = weak.upgrade() else {
                    return Vec::new();
                };
                let this = entity.read(cx);
                let selected = this.state.selected_project;
                let multi_host = this.hosts.hosts.len() > 1;
                let mut items = Vec::new();
                for project in this
                    .state
                    .projects
                    .iter()
                    .filter(|p| this.state.project_is_open(p.id))
                {
                    let weak = weak.clone();
                    let id = project.id;
                    let mut label = project.display_name();
                    if multi_host {
                        let host = this.hosts.ownership.project(id);
                        let host_label = if host == HostKey::Local {
                            tr!("connections.local")
                        } else {
                            this.hosts
                                .get(&host)
                                .map(|h| h.name.clone())
                                .unwrap_or_default()
                        };
                        label = format!("{label} — {host_label}");
                    }
                    items.push(
                        MenuItem::new(label, move |_, cx| {
                            let _ = weak.update(cx, |this, cx| this.select_project(id, cx));
                        })
                        .icon("icons/folder.svg")
                        .selected(selected == Some(id)),
                    );
                }
                if !items.is_empty() {
                    items.push(MenuItem::Separator);
                }
                let add_weak = weak.clone();
                items.push(
                    MenuItem::new(tr!("project.add_project"), move |_, cx| {
                        let _ = add_weak.update(cx, |this, cx| this.add_project(cx));
                    })
                    .icon("icons/folder-new.svg"),
                );
                items
            },
        )
    }
}
