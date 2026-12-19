use crate::chat::Chat;
use crate::chat::tests::testing::{BackendEvent, Command, SessionEvent, TestClient};
use crate::chat::{Message, MessageContent, MessageId, Role};
use agent_client_protocol::v1::schema::SessionId;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{AppContext, Entity, TestAppContext, WindowOptions};
use std::sync::Arc;

/// A window showing one empty conversation, and the agent behind it.
fn screen(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<Chat>, TestClient) {
    cx.update(gpui_kit::init);
    let agents = TestClient::start(cx.background_executor.clone());
    let client = agents.client().clone();
    let (handle, chat) = cx
        .update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    Chat::new(
                        client,
                        std::path::PathBuf::from("/tmp/wings-project"),
                        window,
                        cx,
                    )
                })
            })
        })
        .unwrap();
    (handle, chat, agents)
}

fn messages(count: usize, prefix: &str) -> Vec<Arc<Message>> {
    let base = prefix.bytes().map(u64::from).sum::<u64>() * 1000;
    (0..count)
        .map(|ix| {
            Arc::new(Message {
                id: MessageId::new(base + ix as u64),
                acp_id: None,
                role: Role::Assistant,
                content: vec![MessageContent::Text(format!("{prefix}: Message {ix}"))],
                attachment_start: None,
                local: false,
            })
        })
        .collect()
}

#[gpui_kit::test]
fn transcript_updates_keep_message_identity_and_switch_removes_old_messages(
    cx: &mut TestAppContext,
) {
    let (handle, chat, _agents) = screen(cx);
    cx.update(|cx| {
        chat.update(cx, |chat, cx| {
            chat.sync_messages(&messages(100, "session-a"), cx)
        })
    });
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();

    let first = cx.update(|cx| chat.read(cx).view(0));
    let mut updated = messages(100, "session-a");
    Arc::make_mut(&mut updated[0]).content = vec![MessageContent::Text(format!(
        "{} streamed update",
        updated[0].text()
    ))];
    cx.update(|cx| chat.update(cx, |chat, cx| chat.sync_messages(&updated, cx)));
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert_eq!(cx.update(|cx| chat.read(cx).view(0)), first);
    assert!(
        cx.update(|cx| first.read(cx).message.text())
            .ends_with("streamed update")
    );

    cx.update(|cx| {
        chat.update(cx, |chat, cx| {
            chat.sync_messages(&messages(1, "session-b"), cx)
        })
    });
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert_ne!(cx.update(|cx| chat.read(cx).view(0)), first);
}

#[gpui_kit::test]
fn streaming_follows_only_when_the_reader_is_at_the_tail(cx: &mut TestAppContext) {
    let (handle, chat, _agents) = screen(cx);
    cx.update(|cx| {
        chat.update(cx, |chat, cx| {
            chat.sync_messages(&messages(60, "session-a"), cx)
        })
    });
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert!(cx.update(|cx| chat.read(cx).is_following_tail(cx)));

    let mut streamed = messages(60, "session-a");
    let last = streamed.last_mut().unwrap();
    Arc::make_mut(last).content = vec![MessageContent::Text(format!("{} stream", last.text()))];
    cx.update(|cx| chat.update(cx, |chat, cx| chat.sync_messages(&streamed, cx)));
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert!(cx.update(|cx| chat.read(cx).is_following_tail(cx)));

    cx.update(|cx| chat.update(cx, |chat, cx| chat.scroll_to_item(5, cx)));
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert!(!cx.update(|cx| chat.read(cx).is_following_tail(cx)));
    let reading = cx.update(|cx| chat.read(cx).scroll_top(cx));

    let mut more = streamed.clone();
    more.push(Arc::new(Message {
        id: MessageId::new(999),
        acp_id: None,
        role: Role::Assistant,
        content: vec![MessageContent::Text("more output".into())],
        attachment_start: None,
        local: false,
    }));
    cx.update(|cx| chat.update(cx, |chat, cx| chat.sync_messages(&more, cx)));
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert_eq!(
        cx.update(|cx| chat.read(cx).scroll_top(cx)),
        reading,
        "reading position must survive streaming output"
    );
}

#[gpui_kit::test]
fn a_streamed_chunk_touches_one_message(cx: &mut TestAppContext) {
    let (handle, chat, agents) = screen(cx);
    cx.update_window(handle, |_, _, cx| {
        chat.update(cx, |chat, cx| {
            chat.send("hello".to_owned(), cx);
        });
    })
    .unwrap();
    let next = |cx: &mut TestAppContext| -> Command {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            if let Ok(command) = agents.commands().try_recv() {
                return command;
            }
            assert!(std::time::Instant::now() < deadline, "no command");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    };
    assert!(matches!(next(cx), Command::New { .. }));
    agents.feed_blocking(BackendEvent::Session(SessionEvent::Created {
        id: SessionId::new("stream-session"),
        options: Vec::new(),
    }));
    let session = SessionId::new("stream-session");
    assert!(matches!(next(cx), Command::Prompt { .. }));

    for text in ["first", " answer"] {
        feed(&agents, chunk(&session, text));
    }
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    let views = cx.update(|cx| chat.read(cx).views());
    assert_eq!(views, 2, "one view for the prompt and one for the answer");
}

#[gpui_kit::test]
fn a_sync_send_failure_inside_a_window_callback_restores_the_draft(cx: &mut TestAppContext) {
    let (handle, chat, _agents) = screen(cx);
    cx.update(|cx| {
        chat.update(cx, |chat, _| {
            chat.session_id = Some(SessionId::new("session"));
        });
    });
    cx.update_window(handle, |_, _, cx| {
        chat.update(cx, |chat, cx| {
            assert!(chat.send("keep me".to_owned(), cx));
        });
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert_eq!(cx.update(|cx| chat.read(cx).draft(cx)), "keep me");
    assert_eq!(
        cx.update(|cx| chat.read(cx).state()),
        crate::chat::ChatStatus::Disconnected
    );
}

fn feed(agents: &TestClient, event: SessionEvent) {
    agents.feed_blocking(BackendEvent::Session(event));
}

fn chunk(session: &SessionId, text: &str) -> SessionEvent {
    SessionEvent::Update(Box::new(
        agent_client_protocol::v1::schema::SessionNotification::new(
            SessionId::new(session.to_string()),
            agent_client_protocol::v1::schema::SessionUpdate::AgentMessageChunk(
                agent_client_protocol::v1::schema::ContentChunk::new(text.to_owned().into()),
            ),
        ),
    ))
}
