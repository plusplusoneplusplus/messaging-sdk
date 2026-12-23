//! A session on Slack, against the mock workspace and the in-memory store.
use messaging_core::notify::{NotifyPolicy, Reason};
use messaging_core::{ConversationKind, Draft, ErrorCode, Mention};
use messaging_session::{ChatSession, SessionEvent, SessionOptions, SessionStatus};
use messaging_store::{MemoryStore, SearchQuery};
use slack::mock::{Controller, MockServer, APP_TOKEN, ME, TOKEN};
use slack::{SlackClient, SlackOptions};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

const ANA: &str = "U0ANA";
const BEN: &str = "U0BEN";
const DM: &str = "D0ANA";
const GROUP: &str = "C0GROUP";
const LAUNCH: &str = "C0LAUNCH";

struct Fixture {
    _server: MockServer,
    slack: Controller,
    session: ChatSession,
    events: mpsc::UnboundedReceiver<SessionEvent>,
}

async fn workspace() -> MockServer {
    let server = MockServer::start().await;
    let slack = server.controller();
    slack.add_user(ANA, "Ana");
    slack.add_user(BEN, "Ben");
    slack.add_direct_message(DM, ANA);
    slack.add_group_message(GROUP, &[ANA, BEN]);
    slack.add_channel(LAUNCH, "launch", &[ANA]);
    slack.add_channel("C0ANN", "announcements", &[ANA]);
    server
}

async fn start(server: MockServer, options: SessionOptions) -> Fixture {
    let client = SlackClient::connect(SlackOptions {
        app_token: Some(APP_TOKEN.into()),
        base_url: server.base_url(),
        ..SlackOptions::new(TOKEN)
    })
    .await
    .unwrap();
    let (sender, events) = mpsc::unbounded_channel();
    let session =
        ChatSession::start(Arc::new(client), Arc::new(MemoryStore::new()), options, move |e| {
            let _ = sender.send(e);
        })
        .unwrap();
    Fixture { slack: server.controller(), _server: server, session, events }
}

impl Fixture {
    async fn until<T>(&mut self, mut pick: impl FnMut(SessionEvent) -> Option<T>) -> T {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(found) = pick(self.events.recv().await.expect("events")) {
                    return found;
                }
            }
        })
        .await
        .expect("the event in time")
    }

    async fn synced(&mut self) {
        self.until(|e| matches!(e, SessionEvent::Refreshed).then_some(())).await;
    }

    async fn texts(&self, id: &str) -> Vec<String> {
        let page = self.session.messages(&id.into(), None).await.unwrap();
        page.messages.into_iter().map(|m| m.body.text).collect()
    }
}

#[tokio::test]
async fn lists_chats_with_their_last_message_and_channels_apart() {
    let server = workspace().await;
    let slack = server.controller();
    let read = slack.post(DM, ANA, "old");
    slack.read_elsewhere(DM, &read);
    slack.post(DM, ANA, "lunch?");
    slack.post(GROUP, ME, "mine is read");
    slack.post(LAUNCH, ANA, "ship it");
    let mut f = start(server, SessionOptions::default()).await;
    f.synced().await;

    let chats = f.session.chats().await.unwrap();
    let seen: Vec<_> = chats
        .iter()
        .map(|c| {
            let text = c.last_message.as_ref().map(|m| m.body.text.as_str());
            (c.id.as_str(), c.kind, c.title.as_deref(), text, c.unread)
        })
        .collect();
    assert_eq!(
        seen,
        [
            (GROUP, ConversationKind::Group, Some("Ana, Ben"), Some("mine is read"), Some(false)),
            (DM, ConversationKind::Direct, Some("Ana"), Some("lunch?"), Some(true)),
        ]
    );
    let channels = f.session.channels().await.unwrap();
    let names: Vec<_> = channels.iter().map(|c| c.title.clone().unwrap()).collect();
    assert_eq!(names, ["announcements", "launch"]);
    assert_eq!(f.session.workspace().unwrap().name.as_deref(), Some("Mock workspace"));
    assert_eq!(f.session.status(), SessionStatus { signed_out: false, live: true });
    // Channels stay out of the store, chats are searchable.
    let query = |text: &str| SearchQuery { text: text.into(), conversation: None, limit: 10 };
    assert_eq!(f.session.search(&query("ship")).await.unwrap().len(), 0);
    assert_eq!(f.session.search(&query("lunch")).await.unwrap().len(), 1);
}

#[tokio::test]
async fn live_messages_are_stored_shown_and_notified() {
    let mut f = start(workspace().await, SessionOptions::default()).await;
    f.synced().await;

    f.slack.post(LAUNCH, ANA, "chatter");
    f.slack.post(DM, ANA, "hello");
    let (notification, unread) = f
        .until(|e| match e {
            SessionEvent::Notify { notification, total_unread } => {
                Some((notification, total_unread))
            }
            _ => None,
        })
        .await;
    assert_eq!(notification.conversation.as_str(), DM, "channel chatter stays quiet");
    assert_eq!((notification.reason, unread), (Reason::Direct, 1));
    assert_eq!(notification.sender.as_deref(), Some("Ana"));
    assert_eq!(f.texts(DM).await, ["hello"]);
    let chats = f.session.chats().await.unwrap();
    assert_eq!(chats[0].unread, Some(true));

    let last = chats[0].last_message.as_ref().unwrap().id.clone();
    f.session.mark_read(&DM.into(), &last).await.unwrap();
    f.until(|e| matches!(e, SessionEvent::Clear { total_unread: 0, .. }).then_some(())).await;
    assert_eq!(f.slack.read_up_to(DM).as_deref(), Some(last.as_str()));
    assert_eq!(f.session.chats().await.unwrap()[0].unread, Some(false));

    // A reply to my channel message from before, and a mention.
    let mine = f.slack.post(LAUNCH, ME, "who can test?");
    f.slack.reply(LAUNCH, &mine, ANA, "me");
    f.slack.post(LAUNCH, ANA, &format!("<@{ME}> done"));
    let mut reasons = vec![];
    while reasons.len() < 2 {
        reasons.push(
            f.until(|e| match e {
                SessionEvent::Notify { notification, .. } => Some(notification.reason),
                _ => None,
            })
            .await,
        );
    }
    assert_eq!(reasons, [Reason::Reply, Reason::Mention]);
}

#[tokio::test]
async fn a_chat_that_starts_live_appears_with_its_name() {
    let mut f = start(workspace().await, SessionOptions::default()).await;
    f.synced().await;
    f.slack.add_direct_message("D0BEN", BEN);
    f.slack.post("D0BEN", BEN, "new here");
    f.until(|e| matches!(e, SessionEvent::Notify { .. }).then_some(())).await;
    let chats = f.session.chats().await.unwrap();
    assert_eq!((chats[0].id.as_str(), chats[0].title.as_deref()), ("D0BEN", Some("Ben")));
}

#[tokio::test]
async fn sends_edits_and_deletes_show_in_the_next_read() {
    let mut f = start(workspace().await, SessionOptions::default()).await;
    f.synced().await;
    let dm = DM.into();
    let sent = f.session.send(&dm, Draft::text("one")).await.unwrap();
    assert_eq!(f.texts(DM).await, ["one"]);
    f.session.edit(&dm, &sent, Draft::text("two")).await.unwrap();
    assert_eq!(f.texts(DM).await, ["two"]);
    f.session.react(&dm, &sent, "👍").await.unwrap();
    f.session.delete(&dm, &sent).await.unwrap();
    let page = f.session.messages(&dm, None).await.unwrap();
    assert!(page.messages[0].deleted && page.messages[0].body.text.is_empty());

    let refused = f.session.delete(&dm, &"1.000001".into()).await.unwrap_err();
    assert_eq!(refused.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn direct_messages_show_thread_replies_and_channels_count_them() {
    let server = workspace().await;
    let slack = server.controller();
    let question = slack.post(DM, ANA, "question");
    slack.post(DM, ANA, "later");
    slack.reply(DM, &question, ANA, "in the thread");
    let post = slack.post(LAUNCH, ANA, "post");
    slack.reply(LAUNCH, &post, ANA, "first");
    slack.reply(LAUNCH, &post, ME, "second");
    let mut f = start(server, SessionOptions::default()).await;
    f.synced().await;
    assert_eq!(f.texts(DM).await, ["in the thread", "later", "question"]);
    assert_eq!(f.texts(LAUNCH).await, ["post"]);
    let page = f.session.messages(&LAUNCH.into(), None).await.unwrap();
    assert_eq!(page.messages[0].reply_count, Some(2));
    let thread = f.session.thread(&LAUNCH.into(), &post.as_str().into()).await.unwrap();
    let texts: Vec<_> = thread.iter().map(|m| m.body.text.as_str()).collect();
    assert_eq!(texts, ["post", "first", "second"]);

    let mention = Mention { user: ANA.into(), display_name: "Ana".into() };
    let reply = Draft {
        text: "@Ana third".into(),
        mentions: vec![mention],
        reply_to: Some(post.as_str().into()),
        ..Draft::default()
    };
    f.session.send(&LAUNCH.into(), reply).await.unwrap();
    let last = f.slack.messages(LAUNCH).pop().unwrap().message;
    assert_eq!(last.thread_ts.as_deref(), Some(post.as_str()));
}

#[tokio::test]
async fn long_histories_page_from_the_store_and_the_network() {
    let server = workspace().await;
    let slack = server.controller();
    for n in 0..230 {
        slack.post(DM, ANA, &format!("dm {n}"));
        slack.post(LAUNCH, ANA, &format!("post {n}"));
    }
    let mut f = start(server, SessionOptions::default()).await;
    f.synced().await;
    for (id, name) in [(DM, "dm"), (LAUNCH, "post")] {
        let mut texts = vec![];
        let mut token = None;
        loop {
            let page = f.session.messages(&id.into(), token.as_deref()).await.unwrap();
            texts.extend(page.messages.into_iter().map(|m| m.body.text));
            match page.next {
                Some(next) => token = Some(next),
                None => break,
            }
        }
        let all: Vec<_> = (0..230).rev().map(|n| format!("{name} {n}")).collect();
        assert_eq!(texts, all);
    }
    for token in ["page:999", "nonsense"] {
        for id in [DM, LAUNCH] {
            let refused = f.session.messages(&id.into(), Some(token)).await.err().unwrap();
            assert_eq!(refused.code, ErrorCode::Invalid);
        }
    }
}

#[tokio::test]
async fn messages_missed_while_disconnected_arrive_with_the_next_sync() {
    let mut f = start(workspace().await, SessionOptions::default()).await;
    f.synced().await;
    f.slack.drop_socket();
    f.until(|e| matches!(e, SessionEvent::Status(s) if !s.live).then_some(())).await;
    f.slack.post(DM, ANA, "while away");
    f.slack.connected(2).await;
    f.synced().await;
    assert_eq!(f.texts(DM).await, ["while away"]);
}

#[tokio::test]
async fn a_rate_limit_only_delays_the_sync() {
    let server = workspace().await;
    let slack = server.controller();
    slack.post(DM, ANA, "hello");
    slack.rate_limit_next("conversations.info", Duration::from_secs(1));
    slack.rate_limit_next("users.conversations", Duration::from_secs(1));
    let mut f = start(server, SessionOptions::default()).await;
    f.synced().await;
    assert_eq!(f.session.chats().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_revoked_sign_in_shows_in_the_status() {
    let mut f = start(workspace().await, SessionOptions::default()).await;
    f.synced().await;
    f.slack.revoke();
    let refused = f.session.send(&DM.into(), Draft::text("x")).await.unwrap_err();
    assert_eq!(refused.code, ErrorCode::Authentication);
    f.until(|e| matches!(e, SessionEvent::Status(s) if s.signed_out).then_some(())).await;
}

#[tokio::test]
async fn muted_chats_stay_quiet_and_reads_elsewhere_are_found() {
    let options = SessionOptions {
        mutes: [(GROUP.into(), true)].into(),
        policy: NotifyPolicy {
            groups: messaging_core::notify::GroupAlerts::All,
            ..Default::default()
        },
        refresh: Duration::from_millis(200),
    };
    let mut f = start(workspace().await, options).await;
    f.synced().await;
    f.slack.post(GROUP, ANA, "muted");
    let ts = f.slack.post(DM, ANA, "read me on the phone");
    let from = f
        .until(|e| match e {
            SessionEvent::Notify { notification, .. } => Some(notification.conversation),
            _ => None,
        })
        .await;
    assert_eq!(from.as_str(), DM);
    f.slack.read_elsewhere(DM, &ts);
    let unread = |chats: Vec<messaging_core::Conversation>| {
        chats.into_iter().find(|c| c.id.as_str() == DM).unwrap().unread
    };
    loop {
        f.synced().await;
        if unread(f.session.chats().await.unwrap()) == Some(false) {
            break;
        }
    }
    let group = f.session.chats().await.unwrap().into_iter().find(|c| c.id.as_str() == GROUP);
    assert_eq!(group.unwrap().muted, Some(true));
}

#[tokio::test]
async fn a_closed_session_goes_quiet() {
    let mut f = start(workspace().await, SessionOptions::default()).await;
    f.synced().await;
    f.session.close();
    f.slack.post(DM, ANA, "anyone?");
    tokio::time::sleep(Duration::from_millis(300)).await;
    while let Ok(event) = f.events.try_recv() {
        assert!(!matches!(event, SessionEvent::MessageAdded(_)));
    }
}
