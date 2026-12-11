//! Models page of the Settings screen. Goose owns providers, credentials and sign-in; this page only
//! lists them and sends configuration requests over ACP.

use crate::client::AgentCommand;
use crate::provider::{Defaults, DeviceCode, Provider, ProviderAction, ProviderRequest};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, IconName,
        button::{Button, ButtonVariants},
        input::{Input, InputState},
        menu::{DropdownMenu, PopupMenuItem},
        setting::{SettingGroup, SettingItem, SettingPage},
    },
    *,
};

#[derive(Default)]
enum RequestState {
    #[default]
    Idle,
    Loading,
    Authenticating(String),
}

impl RequestState {
    fn is_busy(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    fn is_authenticating(&self, provider: &str) -> bool {
        matches!(self, Self::Authenticating(id) if id == provider)
    }
}

/// Provider list plus the transient state of the page itself.
pub(crate) struct ModelsState {
    commands: async_channel::Sender<AgentCommand>,
    providers: Vec<Provider>,
    defaults: Defaults,
    expanded: Option<String>,
    device_code: Option<DeviceCode>,
    state: RequestState,
    error: Option<SharedString>,
}

impl ModelsState {
    pub(crate) fn new(commands: async_channel::Sender<AgentCommand>) -> Self {
        Self {
            commands,
            providers: Vec::new(),
            defaults: Defaults::default(),
            expanded: None,
            device_code: None,
            state: RequestState::Idle,
            error: None,
        }
    }

    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.run(ProviderAction::List, cx);
    }

    pub(crate) fn set_device_code(&mut self, code: Option<DeviceCode>, cx: &mut Context<Self>) {
        if code
            .as_ref()
            .is_some_and(|code| !self.state.is_authenticating(&code.provider))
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
        if self.state.is_busy() {
            return;
        }
        self.device_code = None;
        let state = match &action {
            ProviderAction::SignIn { provider } => RequestState::Authenticating(provider.clone()),
            _ => RequestState::Loading,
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
        self.state = state;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = response
                .recv()
                .await
                .unwrap_or_else(|_| Err("Goose closed the connection before answering".to_owned()));
            let _ = this.update(cx, |this, cx| {
                this.state = RequestState::Idle;
                this.device_code = None;
                match result {
                    Ok(setup) => {
                        this.providers = setup.providers;
                        this.defaults = setup.defaults;
                    }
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
                api = api.item(self.api_provider_item(provider, expanded, cx));
            }
        }
        let mut page = SettingPage::new("Models")
            .group(content_group("Default Model").item(self.defaults_item(cx)));
        if let Some(error) = &self.error {
            page = page.description(error.clone());
        } else if self.state.is_busy() {
            page = page.description("Waiting for Goose…");
        }
        if has_subscriptions {
            page = page.group(subscriptions);
        }
        if has_api {
            page = page.group(api);
        }
        if !has_subscriptions && !has_api {
            let status = if self.state.is_busy() {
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

    fn defaults_item(&self, cx: &mut Context<Self>) -> SettingItem {
        let mut providers: Vec<_> = self
            .providers
            .iter()
            .filter(|p| {
                p.visible_in_models() && p.configured && (p.needs_sign_in() || p.uses_api_key())
            })
            .collect();
        providers.sort_by_key(|p| p.name.to_lowercase());
        let selected = self
            .providers
            .iter()
            .find(|p| Some(&p.id) == self.defaults.provider_id.as_ref());
        let provider_label = selected
            .map(|p| p.name.clone())
            .or(self.defaults.provider_id.clone())
            .unwrap_or_else(|| "Choose provider".into());
        let model_label = self
            .defaults
            .model_id
            .clone()
            .unwrap_or_else(|| "Choose model".into());
        let provider_options: Vec<_> = providers
            .iter()
            .map(|p| {
                (
                    p.name.clone(),
                    ProviderAction::SetDefault {
                        provider: p.id.clone(),
                        model: (!p.default_model.is_empty()).then(|| p.default_model.clone()),
                    },
                )
            })
            .collect();
        let mut model_options = Vec::new();
        if let Some(p) = selected {
            model_options.extend(p.models.iter().map(|m| {
                (
                    m.id.clone(),
                    ProviderAction::SetDefault {
                        provider: p.id.clone(),
                        model: Some(m.id.clone()),
                    },
                )
            }));
        }
        let state = cx.entity();
        let busy = self.state.is_busy();
        SettingItem::render(move |_, _, cx| {
            let picker =
                |id: &'static str, label: String, options: Vec<(String, ProviderAction)>| {
                    let state = state.clone();
                    Button::new(id)
                        .label(label)
                        .icon(IconName::ChevronDown)
                        .disabled(busy || options.is_empty())
                        .dropdown_menu(move |mut menu, _, _| {
                            for (label, action) in &options {
                                let state = state.clone();
                                let action = action.clone();
                                menu = menu.item(PopupMenuItem::new(label.clone()).on_click(
                                    move |_, _, cx| {
                                        state.update(cx, |state, cx| state.run(action.clone(), cx));
                                    },
                                ));
                            }
                            menu
                        })
                };
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child("Provider")
                        .child(picker(
                            "default-provider",
                            provider_label.clone(),
                            provider_options.clone(),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child("Model")
                        .child(picker(
                            "default-model",
                            model_label.clone(),
                            model_options.clone(),
                        )),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Changes apply to new chats."),
                )
        })
        .keywords(["Default Model", "Provider", "Model"])
    }

    fn subscription_item(&self, provider: Provider, cx: &mut Context<Self>) -> SettingItem {
        let state = cx.entity();
        let loading = self.state.is_busy();
        let waiting = self.state.is_authenticating(&provider.id);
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
                                            "Account subscription · Configured"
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

    fn api_provider_item(
        &self,
        provider: Provider,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> SettingItem {
        let state = cx.entity();
        let id = provider.id.clone();
        let keywords = [provider.id.clone(), provider.name.clone()];
        let title = provider.name.clone();
        let description = provider.description.clone();
        let keys: Vec<_> = provider.editable_keys().cloned().collect();
        let configured = provider.configured;
        let loading = self.state.is_busy();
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

            body = body.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(description.clone()),
            );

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
            assert!(!state.state.is_busy());
            assert!(state.device_code.is_none());
            assert!(state.error.is_some());
        });
    }

    #[gpui_kit::test]
    fn default_provider_is_explicit_and_only_updates_after_goose_saves(cx: &mut TestAppContext) {
        use crate::provider::{Defaults, Provider, ProviderAction, ProviderSetup};
        use crate::screen::settings::SettingsScreen;
        use gpui_kit::WindowOptions;
        use gpui_kit::test::TestWindowExt;
        cx.update(gpui_kit::init);
        let (commands, requests) = async_channel::unbounded();
        let models = cx.new(|_| ModelsState::new(commands));
        models.update(cx, |state, _| {
            state.providers.push(
                serde_json::from_value::<Provider>(serde_json::json!({
                    "providerId":"chatgpt_codex", "providerName":"ChatGPT Codex",
                    "configured":true, "visibleInSetup":true,
                    "defaultModel":"gpt-5.5",
                    "configKeys":[{"name":"TOKEN", "oauthFlow":true}],
                    "models":[{"id":"gpt-5.5"}]
                }))
                .unwrap(),
            );
        });
        assert!(
            requests.try_recv().is_err(),
            "one configured provider must not auto-select"
        );
        let (handle, _) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                    cx.new(|cx| SettingsScreen::new(models.clone(), cx))
                })
            })
            .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("default-provider", cx);
            window.press("down", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        let AgentCommand::Providers(request) =
            requests.try_recv().expect("selection requests Goose save")
        else {
            panic!()
        };
        assert_eq!(
            request.action,
            ProviderAction::SetDefault {
                provider: "chatgpt_codex".into(),
                model: Some("gpt-5.5".into())
            }
        );
        assert!(models.read_with(cx, |state, _| state.defaults.provider_id.is_none()));
        let providers = models.read_with(cx, |state, _| state.providers.clone());
        request
            .reply
            .send_blocking(Ok(ProviderSetup {
                providers,
                defaults: Defaults {
                    provider_id: Some("chatgpt_codex".into()),
                    model_id: Some("gpt-5.5".into()),
                },
            }))
            .unwrap();
        cx.run_until_parked();
        models.update(cx, |state, cx| {
            assert_eq!(state.defaults.model_id.as_deref(), Some("gpt-5.5"));
            state.run(
                ProviderAction::SetDefault {
                    provider: "chatgpt_codex".into(),
                    model: Some("bad-model".into()),
                },
                cx,
            );
        });
        let AgentCommand::Providers(request) = requests.try_recv().unwrap() else {
            panic!()
        };
        request
            .reply
            .send_blocking(Err("Cannot save model".into()))
            .unwrap();
        cx.run_until_parked();
        models.read_with(cx, |state, _| {
            assert_eq!(state.defaults.model_id.as_deref(), Some("gpt-5.5"));
            assert!(state.error.is_some());
        });
    }
}
