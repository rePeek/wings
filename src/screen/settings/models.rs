//! Models page of the Settings screen. Goose owns providers, credentials and sign-in; this page only
//! lists them and sends configuration requests over ACP.

use crate::client::AgentCommand;
use crate::provider::{DeviceCode, Provider, ProviderAction, ProviderRequest};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, IconName,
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
    authenticating: Option<String>,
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
            authenticating: None,
            loading: false,
            error: None,
        }
    }

    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.run(ProviderAction::List, cx);
    }

    pub(crate) fn set_device_code(&mut self, code: Option<DeviceCode>, cx: &mut Context<Self>) {
        if code
            .as_ref()
            .is_some_and(|code| self.authenticating.as_ref() != Some(&code.provider))
        {
            return;
        }
        self.device_code = code;
        cx.notify();
    }

    fn sign_in(&mut self, provider: String, cx: &mut Context<Self>) {
        self.run(ProviderAction::SignIn { provider }, cx);
    }

    fn save(&mut self, provider: String, fields: Vec<(String, String)>, cx: &mut Context<Self>) {
        self.run(ProviderAction::Save { provider, fields }, cx);
    }

    fn remove(&mut self, provider: String, cx: &mut Context<Self>) {
        self.run(ProviderAction::Remove { provider }, cx);
    }

    /// Sends one action and replaces the list with Goose's answer, so the page
    /// never has to guess whether a change took effect.
    fn run(&mut self, action: ProviderAction, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.device_code = None;
        let authenticating = match &action {
            ProviderAction::SignIn { provider } => Some(provider.clone()),
            _ => None,
        };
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
        self.authenticating = authenticating;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = response
                .recv()
                .await
                .unwrap_or_else(|_| Err("Goose closed the connection before answering".to_owned()));
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                this.device_code = None;
                this.authenticating = None;
                match result {
                    Ok(providers) => this.providers = providers,
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn page(&self, cx: &mut Context<Self>) -> SettingPage {
        let mut entries: Vec<_> = self
            .providers
            .iter()
            .filter(|provider| provider.visible_in_models())
            .filter(|provider| provider.needs_sign_in() || provider.uses_api_key())
            .cloned()
            .collect();
        entries.sort_by_key(|provider| provider.name.to_lowercase());

        // Titled SettingGroups become sidebar children in GPUI Kit. Keep
        // these headings in the content so Models stays a flat navigation item.
        let content_group = |title: &'static str| {
            SettingGroup::new().item(SettingItem::render(move |_, _, cx| {
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().muted_foreground)
                    .child(title)
            }))
        };
        let mut subscriptions = content_group("Subscriptions");
        let mut api = content_group("API Providers");
        let mut has_subscriptions = false;
        let mut has_api = false;
        for provider in entries {
            if provider.needs_sign_in() {
                has_subscriptions = true;
                subscriptions = subscriptions.item(self.subscription_item(provider, cx));
            } else {
                has_api = true;
                let expanded = self.expanded.as_deref() == Some(provider.id.as_str());
                api = api.item(self.provider_item(provider, expanded, None, cx));
            }
        }
        let mut page = SettingPage::new("Models");
        if let Some(error) = &self.error {
            page = page.description(error.clone());
        } else if self.loading {
            page = page.description("Waiting for Goose…");
        }
        if has_subscriptions {
            page = page.group(subscriptions);
        }
        if has_api {
            page = page.group(api);
        }
        if !has_subscriptions && !has_api {
            let status = if self.loading {
                "Asking Goose for its providers…"
            } else {
                "No subscription or API key providers available for setup."
            };
            page = page.group(
                SettingGroup::new().item(SettingItem::render(move |_, _, _| {
                    div().text_sm().child(status)
                })),
            );
        }
        page
    }

    fn subscription_item(&self, provider: Provider, cx: &mut Context<Self>) -> SettingItem {
        let state = cx.entity();
        let loading = self.loading;
        let waiting = self.authenticating.as_deref() == Some(provider.id.as_str());
        let code = self
            .device_code
            .clone()
            .filter(|code| code.provider == provider.id);
        let keywords = [provider.id.clone(), provider.name.clone()];
        SettingItem::render(move |_, _, cx| {
            let id = provider.id.clone();
            let state = state.clone();
            let remove_state = state.clone();
            let mut actions = div().flex().items_center().gap_2().child(
                Button::new(SharedString::from(format!("provider-sign-in-{id}")))
                    .label(if waiting {
                        "Waiting for authorization…"
                    } else if provider.configured {
                        "Sign in again"
                    } else {
                        "Sign in"
                    })
                    .disabled(loading)
                    .on_click(move |_, _, cx| {
                        state.update(cx, |state, cx| state.sign_in(id.clone(), cx));
                    }),
            );
            if provider.configured {
                let state = remove_state;
                let id = provider.id.clone();
                actions = actions.child(
                    Button::new(SharedString::from(format!("provider-remove-{id}")))
                        .ghost()
                        .label("Remove")
                        .disabled(loading)
                        .on_click(move |_, _, cx| {
                            state.update(cx, |state, cx| state.remove(id.clone(), cx));
                        }),
                );
            }
            div()
                .id(SharedString::from(format!("provider-row-{}", provider.id)))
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
                                .child(div().text_sm().child(provider.name.clone()))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(if provider.configured {
                                            "Account subscription · Connected"
                                        } else {
                                            "Account subscription"
                                        }),
                                ),
                        )
                        .child(actions),
                )
                .children(code.clone().map(|code| {
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .text_sm()
                        .child(format!("Open {} and enter this code", code.uri))
                        .child(code.code)
                }))
        })
        .keywords(keywords)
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
        let loading = self.loading;
        let status = if configured {
            format!("Configured · {} models", provider.models.len())
        } else {
            "Not configured".to_owned()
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
                                .when(expanded, |this| {
                                    this.child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(status.clone()),
                                    )
                                }),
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
                        .disabled(loading)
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
                        .disabled(loading)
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
                        .disabled(loading)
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

#[cfg(test)]
mod tests {
    use super::{AgentCommand, DeviceCode, ModelsState};
    use gpui_kit::{AppContext, TestAppContext};

    #[gpui_kit::test]
    fn authentication_is_serialized_and_codes_clear_on_failure(cx: &mut TestAppContext) {
        let (commands, requests) = async_channel::unbounded();
        let state = cx.new(|_| ModelsState::new(commands));
        state.update(cx, |state, cx| state.sign_in("copilot".into(), cx));
        let AgentCommand::Providers(request) = requests.try_recv().unwrap() else {
            panic!()
        };
        state.update(cx, |state, cx| {
            state.set_device_code(
                Some(DeviceCode {
                    provider: "copilot".into(),
                    code: "ABCD".into(),
                    uri: "https://example.com".into(),
                }),
                cx,
            );
            state.refresh(cx);
            state.remove("copilot".into(), cx);
            assert!(state.device_code.is_some());
        });
        assert!(requests.try_recv().is_err());
        request
            .reply
            .send_blocking(Err("Authentication failed".into()))
            .unwrap();
        cx.run_until_parked();
        state.read_with(cx, |state, _| {
            assert!(!state.loading);
            assert!(state.device_code.is_none());
            assert!(state.authenticating.is_none());
            assert!(state.error.is_some());
        });
    }
}
