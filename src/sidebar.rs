use crate::chat::Chat;
use crate::workspace::Workspace;
use gpui_kit::{
    component::{
        ActiveTheme, IconName, Sizable, WindowExt,
        button::{Button, ButtonVariants},
        dialog::{DialogAction, DialogClose, DialogFooter},
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        input::{Input, InputState},
        notification::Notification,
    },
    prelude::FluentBuilder,
    *,
};
use std::{
    cell::Cell,
    path::{Path, PathBuf},
};

pub(crate) struct Sidebar {
    focus: FocusHandle,
    chat: Entity<Chat>,
    workspaces: Vec<PathBuf>,
    error: Option<SharedString>,
}

fn workspace_name(path: &Path) -> String {
    match path.file_name().and_then(|name| name.to_str()) {
        Some(name) => name.to_owned(),
        None => path.to_string_lossy().into_owned(),
    }
}

impl Sidebar {
    pub(crate) fn new(chat: Entity<Chat>, cx: &mut Context<Self>) -> Self {
        let (workspaces, error) = match Workspace::list() {
            Ok(workspaces) => (workspaces, None),
            Err(error) => (Vec::new(), Some(SharedString::from(error.to_string()))),
        };
        Self {
            focus: cx.focus_handle(),
            chat,
            workspaces,
            error,
        }
    }

    fn refresh_workspaces(&mut self, cx: &mut Context<Self>) {
        match Workspace::list() {
            Ok(workspaces) => {
                self.workspaces = workspaces;
                self.error = None;
            }
            Err(error) => self.error = Some(SharedString::from(error.to_string())),
        }
        cx.notify();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let sidebar = cx.entity();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .border_b_1()
            .border_color(cx.theme().tokens.sidebar_border)
            .child(
                Button::new("sidebar-new-workspace")
                    .ghost()
                    .small()
                    .w_full()
                    .icon(IconName::Plus)
                    .label("New workspace")
                    .on_click(move |_, window, cx| {
                        sidebar.update(cx, |sidebar, cx| sidebar.open_create_dialog(window, cx));
                    }),
            )
    }

    fn render_workspaces(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_path = self
            .chat
            .read(cx)
            .workspace()
            .map(|workspace| workspace.path().to_path_buf());
        let hover_bg = cx.theme().sidebar_accent;
        let active_bg = cx.theme().sidebar_accent;
        let active_fg = cx.theme().sidebar_accent_foreground;
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;

        let rows = self.workspaces.iter().map(|path| {
            let active = active_path.as_deref() == Some(path.as_path());
            let name = workspace_name(path);
            let path = path.clone();
            let sidebar = cx.entity();
            div()
                .id(SharedString::from(format!("workspace-{name}")))
                .w_full()
                .px_2()
                .py_1()
                .rounded(cx.theme().radius)
                .text_sm()
                .cursor_pointer()
                .when(active, |this| this.bg(active_bg).text_color(active_fg))
                .when(!active, |this| {
                    this.hover(|style| style.bg(hover_bg).text_color(active_fg))
                })
                .on_click(move |_, window, cx| {
                    let path = path.clone();
                    sidebar.update(cx, |sidebar, cx| sidebar.request_switch(path, window, cx));
                })
                .child(name)
        });

        div()
            .id("sidebar-workspaces")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_1()
            .p_2()
            .overflow_y_scroll()
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_sm().text_color(danger).child(error)),
            )
            .when(self.workspaces.is_empty() && self.error.is_none(), |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child("No workspaces yet."),
                )
            })
            .children(rows)
    }

    fn request_switch(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if !self.chat.read(cx).can_switch_workspace() {
            window.push_notification(
                Notification::warning("Cannot switch workspace while the agent is busy."),
                cx,
            );
            return;
        }
        if self
            .chat
            .read(cx)
            .workspace()
            .is_some_and(|current| current.path() == path)
        {
            return;
        }
        if self.chat.read(cx).has_draft(cx) {
            self.confirm_switch(path, window, cx);
            return;
        }
        self.switch_workspace(path, window, cx);
    }

    fn confirm_switch(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let sidebar = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let sidebar = sidebar.clone();
            let path = path.clone();
            dialog
                .title("Switch workspace?")
                .child("Your current draft will be discarded.")
                .footer(
                    DialogFooter::new()
                        .child(DialogClose::new().trigger(|button| button.label("Cancel")))
                        .child(
                            DialogAction::new()
                                .child(Button::new("workspace-switch-confirm").label("Switch")),
                        ),
                )
                .on_ok(move |_, window, cx| {
                    let path = path.clone();
                    sidebar.update(cx, |sidebar, cx| sidebar.switch_workspace(path, window, cx));
                    true
                })
        });
    }

    fn switch_workspace(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = match Workspace::open(path) {
            Ok(workspace) => workspace,
            Err(error) => {
                window.push_notification(Notification::error(error.to_string()), cx);
                return;
            }
        };
        let opened = self
            .chat
            .update(cx, |chat, cx| chat.open_workspace(workspace, cx));
        if !opened {
            window.push_notification(
                Notification::warning("Cannot switch workspace while the agent is busy."),
                cx,
            );
        }
        cx.notify();
    }

    pub(crate) fn open_create_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Workspace name"));
        let sidebar = cx.entity();
        let initial_focus = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if initial_focus.replace(false) {
                input.read(cx).focus_handle(cx).focus(window, cx);
            }
            let sidebar = sidebar.clone();
            let input_submit = input.clone();
            dialog
                .title("New workspace")
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(Input::new(&input).id("workspace-name"))
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child("~/.wings/workspace/"),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(DialogClose::new().trigger(|button| button.label("Cancel")))
                        .child(
                            DialogAction::new()
                                .child(Button::new("workspace-create").label("Create")),
                        ),
                )
                .on_ok(move |_, window, cx| {
                    let sidebar = sidebar.clone();
                    if !sidebar.read(cx).chat.read(cx).can_switch_workspace() {
                        window.push_notification(
                            Notification::warning(
                                "Cannot switch workspace while the agent is busy.",
                            ),
                            cx,
                        );
                        return false;
                    }
                    let name = input_submit.read(cx).value().to_string();
                    match Workspace::create(&name) {
                        Ok(workspace) => {
                            let path = workspace.path().to_path_buf();
                            sidebar.update(cx, |sidebar, cx| sidebar.refresh_workspaces(cx));
                            window.defer(cx, move |window, cx| {
                                sidebar.update(cx, |sidebar, cx| {
                                    sidebar.request_switch(path, window, cx)
                                });
                            });
                            true
                        }
                        Err(error) => {
                            window.push_notification(Notification::error(error.to_string()), cx);
                            false
                        }
                    }
                })
        });
    }
}

impl Focusable for Sidebar {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EventEmitter<PanelEvent> for Sidebar {}

impl BasePanel for Sidebar {
    fn panel_name(&self) -> &'static str {
        "Sidebar"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for Sidebar {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Sidebar"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    fn title_bar(&self, _: &App) -> bool {
        false
    }
}

impl Render for Sidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_color(cx.theme().sidebar_foreground)
            .child(self.render_header(cx))
            .child(self.render_workspaces(cx))
    }
}
