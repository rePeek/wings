//! Models page of the Settings screen. Goose owns providers, credentials and
//! sign-in; this page only lists them and asks [`Providers`] to run actions.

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
use wings_agent::{
    AgentClient, ConfigKey, Provider, ProvidersSnapshot, editable_keys, needs_sign_in,
    uses_api_key, visible_in_models,
};

/// Provider list plus the transient UI state of this page.
pub(crate) struct ModelsScreen {
    client: AgentClient,
    /// What the catalog looked like when it last changed.
    snapshot: ProvidersSnapshot,
    expanded: Option<String>,
    _watch: Task<()>,
}

impl ModelsScreen {
    pub(crate) fn new(client: AgentClient, cx: &mut Context<Self>) -> Self {
        let snapshot = client.provider_snapshot();
        let screen = cx.weak_entity();
        let mut watch = client.watch_providers();
        let watch_task = cx.spawn(async move |_, cx| {
            loop {
                let Some((receiver, snapshot)) =
                    cx.background_spawn(crate::follow::next_value(watch)).await
                else {
                    return;
                };
                watch = receiver;
                let Some(screen) = screen.upgrade() else {
                    return;
                };
                screen.update(cx, |screen, cx| {
                    screen.snapshot = snapshot;
                    cx.notify();
                });
            }
        });
        Self {
            client,
            snapshot,
            expanded: None,
            _watch: watch_task,
        }
    }

    pub(crate) fn page(&self, cx: &mut Context<Self>) -> SettingPage {
        let (entries, error, busy) = {
            let providers = &self.snapshot;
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
        page.group(refresh_group(self.client.clone(), busy))
    }

    fn defaults_item(&self, _cx: &mut Context<Self>) -> SettingItem {
        let providers = &self.snapshot;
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
        let providers_handle = self.client.clone();
        let busy = providers.is_busy();
        SettingItem::render(move |_, _, cx| {
            let picker =
                |id: &'static str,
                 label: String,
                 options: Vec<(String, (String, Option<String>))>| {
                    let providers = providers_handle.clone();
                    Button::new(id)
                        .label(label)
                        .icon(IconName::ChevronDown)
                        .disabled(busy || options.is_empty())
                        .dropdown_menu(move |mut menu, _, _| {
                            for (label, (provider, model)) in &options {
                                let providers = providers.clone();
                                let provider = provider.clone();
                                let model = model.clone();
                                menu = menu.item(PopupMenuItem::new(label.clone()).on_click(
                                    move |_, _, cx| {
                                        let providers = providers.clone();
                                        let (provider, model) = (provider.clone(), model.clone());
                                        cx.spawn(async move |_| {
                                            providers.set_default_model(provider, model).await;
                                        })
                                        .detach();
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

    fn subscription_item(&self, provider: Provider, _cx: &mut Context<Self>) -> SettingItem {
        let providers = &self.snapshot;
        let loading = providers.is_busy();
        let waiting = providers.is_authenticating(&provider.id);
        let code = providers
            .device_code()
            .cloned()
            .filter(|code| code.provider == provider.id);
        let keywords = [provider.id.clone(), provider.name.clone()];
        let providers_handle = self.client.clone();
        SettingItem::render(move |_, _, cx| {
            let id = provider.id.clone();
            let providers = providers_handle.clone();
            let remove_providers = providers.clone();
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
                        let providers = providers.clone();
                        let id = id.clone();
                        cx.spawn(async move |_| providers.sign_in(id).await)
                            .detach();
                    }),
            );
            if provider.configured {
                let providers = remove_providers;
                let id = provider.id.clone();
                actions = actions.child(
                    Button::new(SharedString::from(format!("provider-remove-{id}")))
                        .ghost()
                        .label("Remove")
                        .disabled(loading)
                        .on_click(move |_, _, cx| {
                            let providers = providers.clone();
                            let id = id.clone();
                            cx.spawn(async move |_| providers.remove_provider(id).await)
                                .detach();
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
        let providers = &self.snapshot;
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
        let providers_handle = self.client.clone();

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
                let providers = providers_handle.clone();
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
                            let providers = providers.clone();
                            cx.spawn(async move |_| {
                                providers.save_provider(provider, fields).await
                            })
                            .detach();
                        }),
                );
            }
            if configured {
                let providers = providers_handle.clone();
                let id = id.clone();
                actions = actions.child(
                    Button::new(SharedString::from(format!("provider-remove-{id}")))
                        .ghost()
                        .label("Remove")
                        .disabled(loading)
                        .on_click(move |_, _, cx| {
                            let providers = providers.clone();
                            let provider = id.clone();
                            cx.spawn(async move |_| providers.remove_provider(provider).await)
                                .detach();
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
fn refresh_group(client: AgentClient, busy: bool) -> SettingGroup {
    SettingGroup::new().item(SettingItem::render(move |_, _, _| {
        let providers = client.clone();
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
                        let providers = providers.clone();
                        cx.spawn(async move |_| providers.refresh_providers().await)
                            .detach();
                    }),
            )
    }))
}
