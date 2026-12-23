//! T2: source adoption, visibility and the UI effect FIFO must precede the
//! registered wake callback; a pure policy test cannot check this handoff.
use super::*;
use crate::application_visibility::ActivityVisibilityState;
use lianyin_share::frontend_wake::FrontendWakeHandle;
use std::time::Duration;

#[tokio::test]
async fn ui_wake_follows_readable_results_and_sleeps_while_hidden() {
    let wake = FrontendWakeHandle::default();
    let visible = ActivityVisibilityState::default().transition(1, true, 1);
    let (visibility, receiver) = watch::channel(visible);
    let (source, events) = mpsc::unbounded_channel();
    let (ingress, effects) = spawn(
        &Handle::current(),
        events,
        RuntimeInputs {
            ui_wake: Some(wake.clone()),
            visibility: Some(receiver),
            ..Default::default()
        },
    );
    let effects = Arc::new(Mutex::new(effects));
    let ready = effects.clone();
    let facts = ingress.store();
    let (notified, mut notifications) = mpsc::unbounded_channel();
    wake.register(move || {
        let effect_ready = ready.lock().unwrap().try_recv().is_ok();
        let authority_ready = facts.snapshot().control_authority_snapshot.is_some();
        notified
            .send((effect_ready, authority_ready))
            .map_err(|e| e.to_string())
    })
    .unwrap();

    source.send(super::tests::authority()).unwrap();
    let first = tokio::time::timeout(Duration::from_secs(1), notifications.recv())
        .await
        .expect("adopted facts did not wake the UI")
        .unwrap();
    assert_eq!(first, (false, true));
    // Rejected duplicate publication is not new UI work. The FIFO marker both
    // provides a barrier and checks that effects are readable inside the wake.
    source.send(super::tests::authority()).unwrap();
    source.send(super::tests::barrier()).unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), notifications.recv())
            .await
            .unwrap()
            .unwrap(),
        (true, true)
    );
    assert!(notifications.try_recv().is_err());

    visibility.send(visible.transition(1, false, 1)).unwrap();
    source.send(super::tests::barrier()).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while effects.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        notifications.try_recv().is_err(),
        "hidden activity must not be woken for UI effects"
    );
    assert!(
        effects.lock().unwrap().try_recv().is_ok(),
        "hidden results remain available for resume"
    );

    visibility.send(visible).unwrap();
    source.send(super::tests::barrier()).unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), notifications.recv())
            .await
            .unwrap()
            .unwrap(),
        (true, true)
    );
}
