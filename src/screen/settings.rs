use gpui_kit::{
    base::StyledExt,
    component::{
        ActiveTheme, FocusableExt, Theme, ThemeMode,
        button::{Button, ButtonVariants},
    },
    *,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Models,
    Appearance,
}

/// Native settings content. The application owns the floating dialog lifecycle.
pub(crate) struct SettingsScreen {
    section: Section,
}

impl SettingsScreen {
    pub(crate) fn new() -> Self {
        Self {
            section: Section::Models,
        }
    }

    fn navigation(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .w(px(136.))
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .border_r_1()
            .border_color(cx.theme().border)
            .pr_3()
            .children([
                (Section::Models, "settings-models", "Models"),
                (Section::Appearance, "settings-appearance", "Appearance"),
            ].into_iter().map(|(section, id, label)| {
                let button = Button::new(id).label(label).w_full().focus_ring(false);
                let button = if self.section == section {
                    button.secondary()
                } else {
                    button.ghost()
                };
                button.on_click(cx.listener(move |this, _, _, cx| {
                    this.section = section;
                    cx.notify();
                }))
            }))
    }

    fn models(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().font_medium().child("Models"))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Configure model providers and authentication."),
            )
            .child(
                div()
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded_md()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().font_medium().child("Login / API Key"))
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("Model configuration is not available in Wings yet. Use an existing configured provider for now."),
                    ),
            )
    }

    fn appearance(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mode = cx.theme().mode;
        let font_size = cx.theme().font_size;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().font_medium().child("Appearance"))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Changes apply immediately for this run."),
            )
            .child(
                div()
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded_md()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(div().text_sm().child("Theme"))
                    .child(
                        div().flex().gap_2().flex_wrap().children([
                            (ThemeMode::Light, "settings-light", "Light"),
                            (ThemeMode::Dark, "settings-dark", "Dark"),
                        ].into_iter().map(|(choice, id, label)| {
                            let button = Button::new(id).label(label);
                            let button = if mode == choice {
                                button.primary()
                            } else {
                                button.secondary()
                            };
                            button.on_click(cx.listener(move |_, _, window, cx| {
                                // Loading a theme may replace typography; preserve
                                // the current size and Wings' existing radius defaults.
                                let size = cx.theme().font_size;
                                let mono = cx.theme().mono_font_size;
                                let radius = cx.theme().radius;
                                let radius_lg = cx.theme().radius_lg;
                                Theme::change(choice, Some(window), cx);
                                Theme::update(cx, |theme| {
                                    theme.font_size = size;
                                    theme.mono_font_size = mono;
                                    theme.radius = radius;
                                    theme.radius_lg = radius_lg;
                                });
                                cx.notify();
                            }))
                        })),
                    )
                    .child(div().border_t_1().border_color(cx.theme().border))
                    .child(div().text_sm().child("Font size"))
                    .child(
                        div().flex().gap_2().flex_wrap().children([
                            (14., "settings-font-14", "14"),
                            (16., "settings-font-16", "16"),
                            (18., "settings-font-18", "18"),
                        ].into_iter().map(|(size, id, label)| {
                            let button = Button::new(id).label(label);
                            let button = if font_size == px(size) {
                                button.primary()
                            } else {
                                button.secondary()
                            };
                            button.on_click(cx.listener(move |_, _, _, cx| {
                                Theme::update(cx, |theme| theme.font_size = px(size));
                                cx.notify();
                            }))
                        })),
                    ),
            )
    }
}

impl Render for SettingsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let navigation = self.navigation(cx);
        let content = match self.section {
            Section::Models => self.models(cx).into_any_element(),
            Section::Appearance => self.appearance(cx).into_any_element(),
        };
        div()
            .w_full()
            .min_h(px(240.))
            .flex()
            .gap_4()
            .child(navigation)
            .child(div().flex_1().min_w_0().child(content))
    }
}
