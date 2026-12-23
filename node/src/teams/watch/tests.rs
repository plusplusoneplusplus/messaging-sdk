use super::*;
use async_trait::async_trait;
use teams::{
    auth::{AccessToken, Audience, TokenProvider},
    ic3::Region,
    notifications::LiveMessage,
    Account, Author, Backend, MessageDetail, MessageId, MessageMetadata, TeamsClient, TenantId,
    UserId,
};

struct UnusedTokens;
#[async_trait]
impl TokenProvider for UnusedTokens {
    async fn acquire(&self, _: &Account, _: Audience, _: bool) -> teams::Result<AccessToken> {
        panic!("watch tests must not acquire credentials")
    }
}

fn session() -> Session {
    TeamsClient::builder(Arc::new(UnusedTokens))
        .ic3_region(Region::Americas)
        .build()
        .unwrap()
        .session(Account::new(
            TenantId::new("fixture-tenant").unwrap(),
            UserId::new("fixture-user").unwrap(),
        ))
}

type Events = Arc<Mutex<Vec<TeamsIc3LiveEvent>>>;

fn watch(notify: Option<TeamsIc3NotifyPolicy>) -> (Watch, Events) {
    let events: Events = Arc::default();
    let sink = events.clone();
    let notifier = notify.map(|policy| {
        Mutex::new(Notifier::new(
            messaging_core::UserId::new("fixture-user"),
            policy.policy().unwrap(),
        ))
    });
    (
        Watch {
            stop: CancellationToken::new(),
            sink: Box::new(move |event| sink.lock().unwrap().push(event)),
            notifier,
            engine: Default::default(),
        },
        events,
    )
}

fn policy(groups: &str) -> Option<TeamsIc3NotifyPolicy> {
    Some(TeamsIc3NotifyPolicy { groups: Some(groups.into()), do_not_disturb: None })
}

fn live(
    session: &Session,
    chat: &str,
    id: &str,
    from: &str,
    kind: Option<ChatKind>,
    mentions: &[&str],
) -> ChangeHint {
    let reference =
        session.conversation(Backend::Ic3, Target::Chat(ChatId::new(chat).unwrap())).unwrap();
    let at = chrono_now() + chrono::Duration::seconds(5);
    ChangeHint::Message(Box::new(LiveMessage {
        conversation: ChatId::new(chat).unwrap(),
        detail: MessageDetail {
            metadata: MessageMetadata {
                reference: session.message_ref(&reference, MessageId::new(id).unwrap()).unwrap(),
                created_at: at,
                modified_at: at,
                deleted: false,
                author: Some(Author::User(UserId::new(from).unwrap())),
            },
            chat_kind: kind,
            root_message_id: None,
            quoted_message_id: None,
            text: "synthetic   preview\ntext".into(),
            text_truncated: false,
            untrusted_html: None,
            html_truncated: false,
            sender_name: Some("Fixture Sender".into()),
            mentioned_users: Some(mentions.iter().map(|u| UserId::new(*u).unwrap()).collect()),
            attachments: vec![],
            reactions: None,
        },
        edited: false,
    }))
}

fn chrono_now() -> chrono::DateTime<chrono::Utc> {
    chrono::Utc::now()
}

fn kinds(events: &Events) -> Vec<String> {
    events
        .lock()
        .unwrap()
        .iter()
        .map(|event| match event {
            TeamsIc3LiveEvent::MessageAdded { .. } => "messageAdded".into(),
            TeamsIc3LiveEvent::MessageEdited { .. } => "messageEdited".into(),
            TeamsIc3LiveEvent::MessageDeleted { .. } => "messageDeleted".into(),
            TeamsIc3LiveEvent::Typing { .. } => "typing".into(),
            TeamsIc3LiveEvent::Read { message_id, .. } => format!("read:{message_id}"),
            TeamsIc3LiveEvent::Changed { .. } => "changed".into(),
            TeamsIc3LiveEvent::Reconcile { reason } => format!("reconcile:{reason}"),
            TeamsIc3LiveEvent::Notify { notification, total_unread } => {
                format!("notify:{}:{}:{}", notification.reason, notification.unread, total_unread)
            }
            TeamsIc3LiveEvent::Retract { total_unread, .. } => format!("retract:{total_unread}"),
            TeamsIc3LiveEvent::Clear { total_unread, .. } => format!("clear:{total_unread}"),
            TeamsIc3LiveEvent::Stopped { reason } => format!("stopped:{reason}"),
        })
        .collect()
}

#[test]
fn direct_messages_notify_with_raw_chat_ids_and_deletion_retracts() {
    let session = session();
    let (watch, events) = watch(policy("mentionsAndReplies"));
    watch.hint(
        live(
            &session,
            "19:dm@unq.gbl.spaces",
            "100",
            "8:orgid:other",
            Some(ChatKind::OneOnOne),
            &[],
        ),
        "fixture-user",
    );
    {
        let events = events.lock().unwrap();
        let TeamsIc3LiveEvent::MessageAdded { message } = &events[0] else { panic!() };
        assert_eq!(message.chat_id, "19:dm@unq.gbl.spaces");
        let TeamsIc3LiveEvent::Notify { notification, .. } = &events[1] else { panic!() };
        assert_eq!(notification.chat_id, "19:dm@unq.gbl.spaces");
        assert_eq!(notification.message_id, "100");
        assert_eq!(notification.preview, "synthetic preview text");
        assert_eq!(notification.sender.as_deref(), Some("Fixture Sender"));
    }
    watch.hint(
        ChangeHint::Deleted {
            conversation: ChatId::new("19:dm@unq.gbl.spaces").unwrap(),
            message: MessageId::new("100").unwrap(),
        },
        "fixture-user",
    );
    assert_eq!(
        kinds(&events),
        ["messageAdded", "notify:direct:1:1", "messageDeleted", "retract:0"]
    );
}

#[test]
fn group_messages_notify_only_on_mentions_by_default_and_reading_clears() {
    let session = session();
    let (watch, events) = watch(policy("mentionsAndReplies"));
    let group = Some(ChatKind::Group);
    watch.hint(live(&session, "19:group@thread.v2", "1", "other", group, &[]), "fixture-user");
    watch.hint(
        live(&session, "19:group@thread.v2", "2", "other", group, &["fixture-user"]),
        "fixture-user",
    );
    watch.read(&ChatId::new("19:group@thread.v2").unwrap());
    watch.read(&ChatId::new("19:group@thread.v2").unwrap());
    assert_eq!(kinds(&events), ["messageAdded", "messageAdded", "notify:mention:2:2", "clear:0"]);
}

#[test]
fn chat_list_teaches_titles_and_kinds_and_muted_chats_stay_quiet() {
    let session = session();
    let (watch, events) = watch(policy("all"));
    let reference = session
        .conversation(Backend::Ic3, Target::Chat(ChatId::new("19:team@thread.v2").unwrap()))
        .unwrap();
    let mut chat = Chat::new(reference, ChatKind::Group);
    chat.title = Some("Fixture topic".into());
    watch.learn(&[chat], "fixture-user");
    watch.hint(live(&session, "19:team@thread.v2", "1", "other", None, &[]), "fixture-user");
    {
        let events = events.lock().unwrap();
        let TeamsIc3LiveEvent::Notify { notification, .. } = &events[1] else { panic!() };
        assert_eq!(notification.title.as_deref(), Some("Fixture topic"));
        assert_eq!(notification.reason, "group");
    }
    assert!(watch.set_muted(&ChatId::new("19:team@thread.v2").unwrap(), true));
    watch.hint(live(&session, "19:team@thread.v2", "2", "other", None, &[]), "fixture-user");
    assert_eq!(kinds(&events), ["messageAdded", "notify:group:1:1", "messageAdded"]);
}

#[test]
fn without_notify_the_watch_streams_live_events_only() {
    let session = session();
    let (watch, events) = watch(None);
    watch.hint(
        live(&session, "19:dm@unq.gbl.spaces", "1", "other", Some(ChatKind::OneOnOne), &[]),
        "fixture-user",
    );
    watch.hint(ChangeHint::Reconcile(ReconcileReason::Reconnected), "fixture-user");
    watch.hint(
        ChangeHint::Typing {
            conversation: ChatId::new("19:dm@unq.gbl.spaces").unwrap(),
            user: UserId::new("other").unwrap(),
        },
        "fixture-user",
    );
    watch.read(&ChatId::new("19:dm@unq.gbl.spaces").unwrap());
    assert!(!watch.set_policy(NotifyPolicy::default()));
    assert!(!watch.set_muted(&ChatId::new("19:dm@unq.gbl.spaces").unwrap(), true));
    assert_eq!(kinds(&events), ["messageAdded", "reconcile:reconnected", "typing"]);
}

#[test]
fn own_messages_and_do_not_disturb_never_notify() {
    let session = session();
    let (watch, events) =
        watch(Some(TeamsIc3NotifyPolicy { groups: None, do_not_disturb: Some(true) }));
    watch.hint(
        live(&session, "19:dm@unq.gbl.spaces", "1", "other", Some(ChatKind::OneOnOne), &[]),
        "fixture-user",
    );
    watch.hint(
        live(&session, "19:dm2@unq.gbl.spaces", "2", "fixture-user", Some(ChatKind::OneOnOne), &[]),
        "fixture-user",
    );
    assert_eq!(kinds(&events), ["messageAdded", "messageAdded"]);
}

#[test]
fn stopped_watch_emits_only_the_stopped_event() {
    let (watch, events) = watch(None);
    watch.stop.cancel();
    watch.hint(ChangeHint::Reconcile(ReconcileReason::Gap), "fixture-user");
    watch.emit(TeamsIc3LiveEvent::Stopped { reason: "unwatched".into() });
    assert_eq!(kinds(&events), ["stopped:unwatched"]);
}

#[test]
fn notify_policy_rejects_unknown_group_modes() {
    for groups in ["", "All", "mentions", "everything"] {
        let policy = TeamsIc3NotifyPolicy { groups: Some(groups.into()), do_not_disturb: None };
        assert_eq!(policy.policy().err().unwrap().code, ErrorCode::Configuration);
    }
    for groups in ["all", "mentionsAndReplies", "off"] {
        let policy = TeamsIc3NotifyPolicy { groups: Some(groups.into()), do_not_disturb: None };
        assert!(policy.policy().is_ok());
    }
}
