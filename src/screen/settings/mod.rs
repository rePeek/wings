mod appearance;
mod models;

pub(crate) use models::ModelsState;

use gpui_kit::{component::setting::Settings, *};

/// Settings content; the application owns the dialog lifecycle.
pub(crate) struct SettingsScreen {
    models: Entity<ModelsState>,
}

impl SettingsScreen {
    pub(crate) fn new(models: Entity<ModelsState>, cx: &mut Context<Self>) -> Self {
        cx.observe(&models, |_, _, cx| cx.notify()).detach();
        Self { models }
    }
}

impl Render for SettingsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let models = self.models.update(cx, |models, cx| models.page(cx));
        div().w_full().h(rems(30.)).child(
            Settings::new("wings-settings")
                .sidebar_width(px(160.))
                .page(models)
                .page(appearance::page()),
        )
    }
}

impl SettingsScreen {
    pub(crate) fn open(
        body: Entity<Self>,
        window: &mut Window,
        cx: &mut App,
        on_cancel: impl Fn(&mut Window, &mut App) + Clone + 'static,
    ) {
        use gpui_kit::component::WindowExt;
        window.open_dialog(cx, move |dialog, _, _| {
            let body = body.clone();
            let on_cancel = on_cancel.clone();
            dialog
                .title("Settings")
                .width(px(640.))
                .centered()
                .content(move |content, _, _| content.child(body.clone()))
                .on_cancel(move |_, window, cx| {
                    on_cancel(window, cx);
                    true
                })
        });
    }
}
