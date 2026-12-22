use super::*;

struct Minimal;

#[async_trait::async_trait]
impl MessagingClient for Minimal {
    fn account(&self) -> Account {
        Account { provider: "test", id: UserId::new("me"), display_name: None }
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }
}

#[tokio::test]
async fn unimplemented_operations_are_unsupported_not_attempted() {
    let client: &dyn MessagingClient = &Minimal;
    let conversation = ConversationId::new("c");
    let error = client.send(&conversation, Draft::text("hi")).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Unsupported);
    assert_eq!(error.delivery, Delivery::NotAttempted);
    assert!(client.conversations(None).await.is_err());
    assert!(client.events().is_err());
    assert_eq!(client.capabilities(), Capabilities::default());
}

#[test]
fn cursors_only_read_back_as_the_type_that_issued_them() {
    let cursor = Cursor::wrap(42u32);
    assert_eq!(*cursor.get::<u32>().unwrap(), 42);
    assert_eq!(cursor.get::<String>().unwrap_err().code, ErrorCode::Invalid);
    assert_eq!(format!("{cursor:?}"), "Cursor([opaque])");
}

#[tokio::test]
async fn overflow_drops_events_then_asks_for_reconcile() {
    let (sender, mut stream) = EventStream::channel(1);
    let changed = |id: &str| Event::ConversationChanged { conversation: id.into(), thread: None };
    sender.send(changed("a"));
    sender.send(changed("b")); // dropped: buffer full
    assert!(
        matches!(stream.next().await, Some(Event::ConversationChanged { conversation, .. }) if conversation.as_str() == "a")
    );
    sender.send(changed("c")); // replaced by a reconcile, which covers it
    assert!(matches!(stream.next().await, Some(Event::Reconcile(ReconcileReason::Overflow))));
    sender.send(changed("d"));
    assert!(
        matches!(stream.next().await, Some(Event::ConversationChanged { conversation, .. }) if conversation.as_str() == "d")
    );
    drop(sender);
    assert!(stream.next().await.is_none());
}

#[test]
fn spans_cut_the_text_at_its_mentions() {
    let mention = |id: &str, name: &str| Mention { user: id.into(), display_name: name.into() };
    let draft = Draft {
        mentions: vec![mention("1", "Sam"), mention("2", "Ada"), mention("3", "Sam")],
        ..Draft::text("hi @Sam and @Sam!")
    };
    let shown: Vec<String> = draft
        .spans()
        .iter()
        .map(|span| match span {
            Span::Text(text) => (*text).to_owned(),
            Span::Mention(mention) => format!("<{}>", mention.user),
        })
        .collect();
    assert_eq!(shown, ["<2>", " ", "hi ", "<1>", " and ", "<3>", "!"]);
    assert!(Draft::text("").spans().is_empty());
}
