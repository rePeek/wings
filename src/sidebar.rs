use crate::keys::ToggleSidebar;
use crate::pane::PaneContent;
use crate::workspace::{Workspace, WorkspaceRecord};
use gpui_kit::{
    assets::IconName as FullIconName,
    base::{InteractiveElementExt, StyledExt},
    component::{
        ActiveTheme, Icon, IconName, Sizable, WindowExt,
        button::{Button, ButtonVariants},
        dialog::{DialogAction, DialogClose, DialogFooter},
        input::{Input, InputState},
    },
    prelude::FluentBuilder,
    *,
};
use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
};

#[derive(Clone)]
pub(crate) enum SidebarEvent {
    OpenWorkspace(PathBuf),
    CreateWorkspace(String),
}

impl EventEmitter<SidebarEvent> for Sidebar {}

pub(crate) struct Sidebar {
    focus: FocusHandle,
    workspace: Entity<Workspace>,
    workspaces: Vec<PathBuf>,
    error: Option<SharedString>,
    drag: Rc<Cell<bool>>,
}

fn workspace_name(path: &Path) -> String {
    match path.file_name().and_then(|name| name.to_str()) {
        Some(name) => name.to_owned(),
        None => path.to_string_lossy().into_owned(),
    }
}

fn attach_window_drag(header: Stateful<Div>, should_move: Rc<Cell<bool>>) -> Stateful<Div> {
    let down = should_move.clone();
    let up = should_move.clone();
    header
        .window_control_area(WindowControlArea::Drag)
        .on_mouse_down(MouseButton::Left, move |_, window, _| {
            down.set(!window.default_prevented());
        })
        .on_mouse_up(MouseButton::Left, move |_, _, _| {
            up.set(false);
        })
        .on_mouse_move(move |event, window, cx| {
            if event.pressed_button != Some(MouseButton::Left) {
                should_move.set(false);
                return;
            }
            if should_move.replace(false) {
                cx.stop_active_drag(window);
                window.start_window_move();
            }
        })
        .on_double_click(|_, window, _| {
            if !window.default_prevented() {
                window.zoom_window();
            }
        })
}

impl Sidebar {
    pub(crate) fn new(workspace: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        let (workspaces, error) = match WorkspaceRecord::list() {
            Ok(workspaces) => (workspaces, None),
            Err(error) => (Vec::new(), Some(SharedString::from(error.to_string()))),
        };
        Self {
            focus: cx.focus_handle(),
            workspace,
            workspaces,
            error,
            drag: Rc::new(Cell::new(false)),
        }
    }

    pub(crate) fn refresh_workspaces(&mut self, cx: &mut Context<Self>) {
        match WorkspaceRecord::list() {
            Ok(workspaces) => {
                self.workspaces = workspaces;
                self.error = None;
            }
            Err(error) => self.error = Some(SharedString::from(error.to_string())),
        }
        cx.notify();
    }

    fn render_header(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        let focus = self.focus.clone();
        let header = div()
            .id("sidebar-header")
            .h(px(52.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(FullIconName::Feather).with_size(px(18.)))
                    .child(div().text_sm().font_semibold().child("Wings")),
            )
            .child(
                Button::new("sidebar-collapse")
                    .ghost()
                    .small()
                    .w(px(36.))
                    .h(px(36.))
                    .icon(IconName::PanelLeftClose)
                    .accessibility_label("Collapse sidebar")
                    .tooltip("Collapse sidebar")
                    .on_click(move |_, window, cx| {
                        focus.focus(window, cx);
                        window.dispatch_action(Box::new(ToggleSidebar), cx);
                    }),
            );
        attach_window_drag(header, self.drag.clone())
    }

    fn render_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let sidebar = cx.entity();
        let hover_bg = cx.theme().sidebar_accent;
        let radius = cx.theme().radius;
        div().px_3().child(
            div()
                .id("sidebar-new-workspace")
                .h(px(36.))
                .w_full()
                .px_2()
                .rounded(radius)
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .cursor_pointer()
                .hover(move |style| style.bg(hover_bg))
                .on_click(move |_, window, cx| {
                    sidebar.update(cx, |sidebar, cx| sidebar.open_create_dialog(window, cx));
                })
                .child(Icon::new(IconName::Plus).with_size(px(18.)))
                .child("New workspace"),
        )
    }

    fn render_workspaces(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_path = self.workspace.read(cx).path().map(ToOwned::to_owned);
        let hover_bg = cx.theme().sidebar_accent;
        let active_bg = cx.theme().sidebar_accent;
        let active_fg = cx.theme().sidebar_accent_foreground;
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let radius = cx.theme().radius;

        let rows = self.workspaces.iter().map(|path| {
            let active = active_path.as_deref() == Some(path.as_path());
            let name = workspace_name(path);
            let path = path.clone();
            let sidebar = cx.entity();
            let icon = if active {
                IconName::FolderOpen
            } else {
                IconName::FolderClosed
            };
            div()
                .id(SharedString::from(format!("workspace-{name}")))
                .h(px(36.))
                .w_full()
                .px_2()
                .rounded(radius)
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .cursor_pointer()
                .when(active, |this| this.bg(active_bg).text_color(active_fg))
                .when(!active, |this| {
                    this.hover(move |style| style.bg(hover_bg).text_color(active_fg))
                })
                .on_click(move |_, _, cx| {
                    let path = path.clone();
                    sidebar.update(cx, |_, cx| cx.emit(SidebarEvent::OpenWorkspace(path)));
                })
                .child(Icon::new(icon).with_size(px(18.)))
                .child(div().flex_1().min_w_0().truncate().child(name))
        });

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .px_3()
            .pb_3()
            .child(
                div()
                    .pt_4()
                    .pb_1()
                    .px_2()
                    .text_xs()
                    .font_medium()
                    .text_color(muted)
                    .child("Workspaces"),
            )
            .child(
                div()
                    .id("sidebar-workspaces")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .overflow_y_scroll()
                    .children(self.error.clone().map(|error| {
                        div()
                            .px_2()
                            .py_1()
                            .text_sm()
                            .text_color(danger)
                            .child(error)
                    }))
                    .when(self.workspaces.is_empty() && self.error.is_none(), |this| {
                        this.child(
                            div()
                                .px_2()
                                .py_1()
                                .text_sm()
                                .text_color(muted)
                                .child("No workspaces yet."),
                        )
                    })
                    .children(rows),
            )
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
                .on_ok(move |_, _, cx| {
                    let sidebar = sidebar.clone();
                    let name = input_submit.read(cx).value().to_string();
                    sidebar.update(cx, |_, cx| cx.emit(SidebarEvent::CreateWorkspace(name)));
                    true
                })
        });
    }
}

impl Focusable for Sidebar {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl PaneContent for Sidebar {
    const NAME: &'static str = "sidebar";

    fn title(&self, _: &App) -> SharedString {
        "Workspaces".into()
    }

    fn can_close(&self, _: &App) -> bool {
        false
    }
}

impl Render for Sidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .child(self.render_header(cx))
            .child(self.render_actions(cx))
            .child(self.render_workspaces(cx))
    }
}
