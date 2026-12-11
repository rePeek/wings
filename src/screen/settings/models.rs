//! Models page of the Settings screen. Goose owns providers, credentials and sign-in; this page only
//! lists them and sends configuration requests over ACP.

use crate::client::AgentCommand;
use crate::provider::{DeviceCode, Provider, ProviderAction, ProviderRequest};
use gpui_kit::{
    component::{
        ActiveTheme, IconName,
        button::{Button, ButtonVariants},
        input::{Input, InputState},
        setting::{SettingGroup, SettingItem, SettingPage},
    },
    *,
};

/// Provider list plus the transient state of the page itself.
pub(crate) struct ModelsState {
    commands: async_channel::Sender<AgentCommand>,
    providers: Vec<Provider>,
    expanded: Option<String>,
    device_code: Option<DeviceCode>,
    loading: bool,
    error: Option<SharedString>,
}

impl ModelsState {
    pub(crate) fn new(commands: async_channel::Sender<AgentCommand>) -> Self {
        Self {
            commands,
            providers: Vec::new(),
            expanded: None,
            device_code: None,
            loading: false,
            error: None,
        }
    }

    /// The provider Wings asks Goose to use for new sessions.
    ///
    /// With a single configured provider there is nothing to choose. With
    /// several, Wings passes no preference and Goose keeps whatever provider
    /// its own configuration names.
    pub(crate) fn selected_provider(&self) -> Option<String> {
        let mut configured = self.providers.iter().filter(|provider| provider.configured);
        let provider = configured.next()?;
        if configured.next().is_some() {
            return None;
        }
        Some(provider.id.clone())
    }

    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.run(ProviderAction::List, cx);
    }

    pub(crate) fn set_device_code(&mut self, code: Option<DeviceCode>, cx: &mut Context<Self>) {
        self.device_code = code;
        cx.notify();
    }

    fn sign_in(&mut self, provider: String, cx: &mut Context<Self>) {
        self.device_code = None;
        self.run(ProviderAction::SignIn { provider }, cx);
    }

    fn save(&mut self, provider: String, fields: Vec<(String, String)>, cx: &mut Context<Self>) {
        self.run(ProviderAction::Save { provider, fields }, cx);
    }

    fn remove(&mut self, provider: String, cx: &mut Context<Self>) {
        self.device_code = None;
        self.run(ProviderAction::Remove { provider }, cx);
    }

    /// Sends one action and replaces the list with Goose's answer, so the page
    /// never has to guess whether a change took effect.
    fn run(&mut self, action: ProviderAction, cx: &mut Context<Self>) {
        let (reply, response) = async_channel::bounded(1);
        let request = ProviderRequest { action, reply };
        if self
            .commands
            .send_blocking(AgentCommand::Providers(request))
            .is_err()
        {
            self.error = Some("Goose is not running".into());
            cx.notify();
            return;
        }
        self.loading = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = response
                .recv()
                .await
                .unwrap_or_else(|_| Err("Goose closed the connection before answering".to_owned()));
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match result {
                    Ok(providers) => {
                        this.providers = providers;
                        if let Some(code) = &this.device_code
                            && !this
                                .providers
                                .iter()
                                .any(|provider| provider.id == code.provider && provider.configured)
                        {
                            this.device_code = None;
                        }
                    }
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn page(&self, cx: &mut Context<Self>) -> SettingPage {
        let mut entries: Vec<Provider> = self
            .providers
            .iter()
            .filter(|provider| provider.visible_in_setup || provider.configured)
            .cloned()
            .collect();
        entries.sort_by_key(|provider| (!provider.configured, provider.name.to_lowercase()));

        let mut group = SettingGroup::new().title("Providers");
        if entries.is_empty() {
            let status = if self.loading {
                "Asking Goose for its providers…"
            } else {
                "No providers reported by Goose."
            };
            group = group.item(SettingItem::render(move |_, _, _| {
                div().text_sm().child(status)
            }));
        }
        for provider in entries {
            let expanded = self.expanded.as_deref() == Some(provider.id.as_str());
            let device_code = self
                .device_code
                .clone()
                .filter(|code| code.provider == provider.id);
            group = group.item(self.provider_item(provider, expanded, device_code, cx));
        }

        let description: SharedString = match (&self.error, self.loading) {
            (Some(error), _) => error.clone(),
            (None, true) => "Asking Goose…".into(),
            (None, false) if self.providers.is_empty() => "No providers reported by Goose.".into(),
            (None, false) => "Goose stores credentials and signs in to subscriptions. Changes apply to new sessions."
                .into(),
        };
        SettingPage::new("Models")
            .description(description)
            .group(group)
    }

    fn provider_item(
        &self,
        provider: Provider,
        expanded: bool,
        device_code: Option<DeviceCode>,
        cx: &mut Context<Self>,
    ) -> SettingItem {
        let state = cx.entity();
        let id = provider.id.clone();
        let keywords = [provider.id.clone(), provider.name.clone()];
        let title = provider.name.clone();
        let description = provider.description.clone();
        let keys: Vec<_> = provider.editable_keys().cloned().collect();
        let needs_sign_in = provider.needs_sign_in();
        let configured = provider.configured;
        let status = if configured {
            format!("Configured · {} models", provider.models.len())
        } else if provider.available {
            "Not configured".to_owned()
        } else {
            "Runtime not installed".to_owned()
        };

        SettingItem::render(move |_, window, cx| {
            let mut body = div()
                .id(SharedString::from(format!("provider-row-{id}")))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(div().text_sm().child(title.clone()))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(status.clone()),
                                ),
                        )
                        .child({
                            let state = state.clone();
                            let id = id.clone();
                            Button::new(SharedString::from(format!("provider-toggle-{id}")))
                                .ghost()
                                .icon(if expanded {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                })
                                .accessibility_label(format!("Configure {id}"))
                                .on_click(move |_, _, cx| {
                                    let id = id.clone();
                                    state.update(cx, |state, cx| {
                                        state.expanded = (state.expanded.as_deref()
                                            != Some(id.as_str()))
                                        .then_some(id);
                                        cx.notify();
                                    });
                                })
                        }),
                );

            if !expanded {
                return body;
            }

            body = body
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(description.clone()),
                )
                .children(device_code.clone().map(|code| {
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .text_xs()
                        .child(format!("Open {} and enter this code", code.uri))
                        .child(div().text_sm().child(code.code))
                }));

            let mut inputs = Vec::new();
            for key in &keys {
                let input = window.use_keyed_state(
                    SharedString::from(format!("provider-{id}-{}", key.name)),
                    cx,
                    |window, cx| {
                        let state = InputState::new(window, cx);
                        if key.secret {
                            state.masked(true)
                        } else {
                            state
                        }
                    },
                );
                let label = if key.label.is_empty() {
                    key.name.clone()
                } else {
                    key.label.clone()
                };
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_xs().child(label))
                        .child(Input::new(&input).w_full()),
                );
                inputs.push((key.name.clone(), input));
            }

            let mut actions = div().flex().items_center().gap_2();
            if needs_sign_in {
                let state = state.clone();
                let id = id.clone();
                actions = actions.child(
                    Button::new(SharedString::from(format!("provider-sign-in-{id}")))
                        .primary()
                        .label(if configured {
                            "Sign in again"
                        } else {
                            "Sign in"
                        })
                        .on_click(move |_, _, cx| {
                            let provider = id.clone();
                            state.update(cx, |state, cx| state.sign_in(provider, cx));
                        }),
                );
            }
            if !keys.is_empty() {
                let state = state.clone();
                let id = id.clone();
                actions = actions.child(
                    Button::new(SharedString::from(format!("provider-save-{id}")))
                        .label("Save")
                        .on_click(move |_, _, cx| {
                            let fields: Vec<(String, String)> = inputs
                                .iter()
                                .filter_map(|(key, input)| {
                                    let value = input.read(cx).value().to_string();
                                    (!value.trim().is_empty()).then_some((key.clone(), value))
                                })
                                .collect();
                            if fields.is_empty() {
                                return;
                            }
                            let provider = id.clone();
                            state.update(cx, |state, cx| state.save(provider, fields, cx));
                        }),
                );
            }
            if configured {
                let state = state.clone();
                let id = id.clone();
                actions = actions.child(
                    Button::new(SharedString::from(format!("provider-remove-{id}")))
                        .ghost()
                        .label("Remove")
                        .on_click(move |_, _, cx| {
                            let provider = id.clone();
                            state.update(cx, |state, cx| state.remove(provider, cx));
                        }),
                );
            }

            body.child(actions)
        })
        .keywords(keywords)
    }
}
