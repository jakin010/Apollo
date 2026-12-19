use super::CancelToken;

#[test]
fn a_new_token_is_not_cancelled() {
    assert!(!CancelToken::new().is_cancelled());
    assert!(!CancelToken::default().is_cancelled());
}

#[test]
fn a_fired_token_stays_fired() {
    let token = CancelToken::new();
    token.cancel();
    assert!(token.is_cancelled());
    token.cancel();
    assert!(token.is_cancelled());
}

#[test]
fn firing_one_clone_fires_every_clone() {
    let token = CancelToken::new();
    let clone = token.clone();
    let later = clone.clone();
    clone.cancel();
    assert!(token.is_cancelled());
    assert!(later.is_cancelled());
}

#[test]
fn separate_tokens_do_not_share_their_state() {
    let fired = CancelToken::new();
    let other = CancelToken::new();
    fired.cancel();
    assert!(!other.is_cancelled());
}

#[test]
fn a_token_fired_on_another_thread_is_seen_here() {
    fn send_and_sync<T: Send + Sync>() {}
    send_and_sync::<CancelToken>();
    let token = CancelToken::new();
    let remote = token.clone();
    std::thread::spawn(move || remote.cancel()).join().unwrap();
    assert!(token.is_cancelled());
}
