//! Models page of the Settings screen. Goose owns providers, credentials and
//! sign-in; this page only lists them and asks [`Providers`] to run actions.

use crate::general::acp::{ConfigKey, Provider};
use crate::general::provider::{
    Providers, editable_keys, needs_sign_in, uses_api_key, visible_in_models,
};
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

/// Provider list plus the transient UI state of this page.
pub(crate) struct ModelsScreen {
    providers: Entity<Providers>,
    expanded: Option<String>,
}

impl ModelsScreen {
    pub(crate) fn new(providers: Entity<Providers>) -> Self {
        Self {
            providers,
            expanded: None,
        }
    }

    pub(crate) fn page(&self, cx: &mut Context<Self>) -> SettingPage {
        let (entries, error, busy) = {
            let providers = self.providers.read(cx);
            let mut entries: Vec<_> = providers
                .providers()
                .iter()
                .filter(|provider| visible_in_models(provider))
                .filter(|provider| needs_sign_in(provider) || uses_api_key(provider))
                .cloned()
                .collect();
            entries.sort_by_key(|provider| provider.name.to_lowercase());
            (
                entries,
                providers.error().map(str::to_owned),
                providers.is_busy(),
            )
        };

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
            if needs_sign_in(&provider) {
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
        if let Some(error) = error {
            page = page.description(error);
        } else if busy {
            page = page.description("Waiting for Goose…");
        }
        if has_subscriptions {
            page = page.group(subscriptions);
        }
        if has_api {
            page = page.group(api);
        }
        if !has_subscriptions && !has_api {
            let status = if busy {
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
        page.group(refresh_group(self.providers.clone(), busy))
    }

    fn defaults_item(&self, cx: &mut Context<Self>) -> SettingItem {
        let providers = self.providers.read(cx);
        let mut entries: Vec<&Provider> = providers
            .providers()
            .iter()
            .filter(|p| {
                visible_in_models(p) && p.configured && (needs_sign_in(p) || uses_api_key(p))
            })
            .collect();
        entries.sort_by_key(|p| p.name.to_lowercase());
        let selected = providers
            .providers()
            .iter()
            .find(|p| Some(&p.id) == providers.defaults().provider_id.as_ref());
        let provider_label = selected
            .map(|p| p.name.clone())
            .or(providers.defaults().provider_id.clone())
            .unwrap_or_else(|| "Choose provider".into());
        let model_label = providers
            .defaults()
            .model_id
            .clone()
            .unwrap_or_else(|| "Choose model".into());
        let provider_options: Vec<(String, (String, Option<String>))> = entries
            .iter()
            .map(|p| {
                (
                    p.name.clone(),
                    (
                        p.id.clone(),
                        (!p.default_model.is_empty()).then(|| p.default_model.clone()),
                    ),
                )
            })
            .collect();
        let mut model_options = Vec::new();
        if let Some(p) = selected {
            model_options.extend(
                p.models
                    .iter()
                    .map(|m| (m.id.clone(), (p.id.clone(), Some(m.id.clone())))),
            );
        }
        let providers_entity = self.providers.clone();
        let busy = providers.is_busy();
        SettingItem::render(move |_, _, cx| {
            let picker =
                |id: &'static str,
                 label: String,
                 options: Vec<(String, (String, Option<String>))>| {
                    let providers_entity = providers_entity.clone();
                    Button::new(id)
                        .label(label)
                        .icon(IconName::ChevronDown)
                        .disabled(busy || options.is_empty())
                        .dropdown_menu(move |mut menu, _, _| {
                            for (label, (provider, model)) in &options {
                                let providers_entity = providers_entity.clone();
                                let provider = provider.clone();
                                let model = model.clone();
                                menu = menu.item(PopupMenuItem::new(label.clone()).on_click(
                                    move |_, _, cx| {
                                        providers_entity.update(cx, |state, cx| {
                                            state.set_default(provider.clone(), model.clone(), cx);
                                        });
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
        let providers = self.providers.read(cx);
        let loading = providers.is_busy();
        let waiting = providers.is_authenticating(&provider.id);
        let code = providers
            .device_code()
            .cloned()
            .filter(|code| code.provider == provider.id);
        let keywords = [provider.id.clone(), provider.name.clone()];
        let providers_entity = self.providers.clone();
        SettingItem::render(move |_, _, cx| {
            let id = provider.id.clone();
            let providers_entity = providers_entity.clone();
            let remove_state = providers_entity.clone();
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
                        providers_entity.update(cx, |state, cx| state.sign_in(id.clone(), cx));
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
        let providers = self.providers.read(cx);
        let id = provider.id.clone();
        let keywords = [provider.id.clone(), provider.name.clone()];
        let title = provider.name.clone();
        let description = provider.description.clone();
        let keys: Vec<ConfigKey> = editable_keys(&provider).cloned().collect();
        let configured = provider.configured;
        let loading = providers.is_busy();
        let status = if configured {
            format!("Configured · {} models", provider.models.len())
        } else {
            "Not configured".to_owned()
        };
        let screen = cx.entity();
        let providers_entity = self.providers.clone();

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
                            let screen = screen.clone();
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
                                    screen.update(cx, |state, cx| {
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
                let state = providers_entity.clone();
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
                let state = providers_entity.clone();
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

/// Goose owns the catalog, so a manual refresh is the only way to see a change
/// made outside Wings without reopening Settings.
fn refresh_group(providers: Entity<Providers>, busy: bool) -> SettingGroup {
    SettingGroup::new().item(SettingItem::render(move |_, _, _| {
        let providers = providers.clone();
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child("Provider list")
            .child(
                Button::new("providers-refresh")
                    .ghost()
                    .label("Refresh")
                    .disabled(busy)
                    .on_click(move |_, _, cx| {
                        providers.update(cx, |providers, cx| providers.refresh(cx));
                    }),
            )
    }))
}

#[cfg(test)]
mod tests {
    use crate::general::acp::{
        Backend, Command, Defaults, Provider, ProviderAction, ProviderSetup,
    };
    use crate::general::config::Config;
    use crate::general::provider::Providers;
    use crate::screen::settings::SettingsScreen;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, TestAppContext, WindowOptions};

    #[gpui_kit::test]
    fn default_provider_is_explicit_and_only_updates_after_goose_saves(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (commands, requests) = async_channel::unbounded();
        let providers = cx.new(|_| Providers::new(Backend::from_sender(commands)));
        providers.update(cx, |state, _| {
            state.set_providers(vec![
                serde_json::from_value::<Provider>(serde_json::json!({
                    "providerId":"chatgpt_codex", "providerName":"ChatGPT Codex",
                    "configured":true, "visibleInSetup":true,
                    "defaultModel":"gpt-5.5",
                    "configKeys":[{"name":"TOKEN", "oauthFlow":true}],
                    "models":[{"id":"gpt-5.5"}]
                }))
                .unwrap(),
            ]);
        });
        assert!(
            requests.try_recv().is_err(),
            "one configured provider must not auto-select"
        );
        let (handle, _) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                    let config = cx.new(|_| {
                        Config::with_path(std::env::temp_dir().join("wings-models-test.json"))
                    });
                    cx.new(|cx| SettingsScreen::new(providers.clone(), config, cx))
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
        let Command::Providers(request) =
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
        assert!(providers.read_with(cx, |state, _| state.defaults().provider_id.is_none()));
        let list = providers.read_with(cx, |state, _| state.providers().to_vec());
        request
            .reply
            .send_blocking(Ok(ProviderSetup {
                providers: list,
                defaults: Defaults {
                    provider_id: Some("chatgpt_codex".into()),
                    model_id: Some("gpt-5.5".into()),
                },
            }))
            .unwrap();
        cx.run_until_parked();
        providers.update(cx, |state, cx| {
            assert_eq!(state.defaults().model_id.as_deref(), Some("gpt-5.5"));
            state.set_default("chatgpt_codex".into(), Some("bad-model".into()), cx);
        });
        cx.run_until_parked();
        let Command::Providers(request) = requests.try_recv().unwrap() else {
            panic!()
        };
        request
            .reply
            .send_blocking(Err("Cannot save model".into()))
            .unwrap();
        cx.run_until_parked();
        providers.read_with(cx, |state, _| {
            assert_eq!(state.defaults().model_id.as_deref(), Some("gpt-5.5"));
            assert!(state.error().is_some());
        });
    }
}
