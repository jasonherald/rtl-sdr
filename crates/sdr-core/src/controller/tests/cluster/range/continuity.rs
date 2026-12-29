//! A search compares the receiver's loss marker at each read with the one
//! it took after its tune. Loss from before that tune must not end it (#1184).
use super::*;

fn failed_with_a_gap(events: &RangeEvents) -> bool {
    matches!(
        events.try_recv().unwrap().kind,
        Event::Failed(reason) if reason.contains("gap in the IQ stream")
    )
}

#[test]
fn a_search_runs_after_a_loss_earlier_in_the_session() {
    let mut rig = Rig::new(None);
    rig.read(Input::Gap);
    let events = start(&mut rig, pair());
    let hit = acquire(&mut rig, &events, Input::Upper);
    assert_eq!(hit.target.frequency_hz, UPPER);
}

#[test]
fn a_loss_in_blocks_dropped_at_the_retune_does_not_end_the_search() {
    let mut rig = Rig::new(None);
    // Still queued when the search tunes, so the app never reads it.
    rig.input.send(Input::Gap).unwrap();
    let events = start(&mut rig, pair());
    let hit = acquire(&mut rig, &events, Input::Upper);
    assert_eq!(hit.target.frequency_hz, UPPER);
}

#[test]
fn a_gap_ends_the_search_and_the_next_search_runs() {
    let mut rig = Rig::new(None);
    let away = RangeSettings {
        direction: Direction::Down,
        ..wide()
    };
    let first = start(&mut rig, away);
    rig.read(Input::Gap);
    assert!(failed_with_a_gap(&first));
    let next = begin(&mut rig, 2, pair());
    assert!(matches!(
        next.try_recv().unwrap().kind,
        Event::Window { .. }
    ));
    let hit = acquire(&mut rig, &next, Input::Upper);
    assert_eq!(hit.target.frequency_hz, UPPER);
}
