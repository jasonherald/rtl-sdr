use super::*;

#[test]
fn lockout_requires_new_coverage_and_resumes_by_frequency_across_seams() {
    for (direction, hz) in [(Direction::Up, [A, B, C]), (Direction::Down, [C, B, A])] {
        let g = grid(direction, C);
        let mut s = RangeSweep::new(SESSION, g, hz.chunks(1), &BTreeSet::new()).expect("plan");
        settle(&mut s);
        frame(&mut s, 100, [false], None);
        settle(&mut s);
        let mid = confirm(&mut s);
        s.command(Command::Hold(mid)).expect("pin");
        let lock = s.command(Command::Lockout(mid)).expect("lock out middle");
        assert_eq!(lock.retired, Some(mid));
        assert_eq!(lock.status.phase, Phase::NeedsPlan);
        assert!(!lock.status.held);
        let old = mid.visit;
        assert!(matches!(
            s.push(old, &[], |_, _| {}),
            Err(SweepError::WrongVisit)
        ));
        let locked = BTreeSet::from([B]);
        assert_eq!(s.lockouts(), &locked);
        assert!(s.replan(old, hz.chunks(1), &BTreeSet::new()).is_err());
        assert!(s.replan(old, hz.chunks(1), &locked).is_err());
        s.replan(old, [&[hz[0], hz[2]][..]], &locked)
            .expect("legal merged window");
        settle(&mut s);
        frame(&mut s, 10, [true; 2], None);
        let last = frame(&mut s, 50, [true; 2], OPEN)
            .status
            .owner()
            .expect("last");
        assert_eq!(last.frequency_hz, hz[2]);
        assert!(
            s.replan(last.visit, hz.chunks(1), &BTreeSet::new())
                .is_err()
        );
        s.command(Command::Skip(last)).expect("skip last");
        frame(&mut s, 150, [true; 2], None);
        // Unlock explicitly between passes. The new plan's middle point is B.
        assert!(s.replan(old, hz.chunks(1), &BTreeSet::new()).is_err());
        s.replan(last.visit, hz.chunks(1), &BTreeSet::new())
            .expect("restore");
        assert!(s.lockouts().is_empty());
        settle(&mut s);
        frame(&mut s, 100, [false], None);
        settle(&mut s);
        assert_eq!(confirm(&mut s).frequency_hz, B);
    }
}

#[test]
fn final_lockout_is_terminal_and_a_fresh_session_can_restore_it() {
    let mut s = single(A);
    let t = confirm(&mut s);
    let final_status = s.command(Command::Lockout(t)).expect("last point");
    assert_eq!(final_status.retired, Some(t));
    assert_eq!(final_status.status.phase, Phase::Empty);
    assert_eq!(s.command(STOP), None);
    let empty = RangeSweep::new(SESSION + 1, s.grid, [], s.lockouts()).expect("empty plan");
    assert_eq!(empty.status().phase, Phase::Empty);
    let mut fresh = RangeSweep::new(SESSION + 2, s.grid, [&[A][..]], &BTreeSet::new())
        .expect("unlock and restart");
    settle(&mut fresh);
    let next = confirm(&mut fresh);
    assert_eq!(next.frequency_hz, t.frequency_hz);
    assert_eq!(fresh.command(Command::Lockout(t)), None);
    assert_eq!(fresh.command(STOP), None);
    assert_eq!(fresh.status().owner(), Some(next));
}

#[test]
fn unlock_cannot_shortcut_a_skipped_singleton_dwell() {
    let mut s = RangeSweep::new(
        SESSION,
        grid(Direction::Up, B),
        [&[B][..]],
        &BTreeSet::from([A]),
    )
    .expect("plan");
    settle(&mut s);
    let owner = confirm(&mut s);
    s.command(Command::Skip(owner)).expect("skip");
    let restore = |s: &mut RangeSweep| s.replan(owner.visit, [&[A, B][..]], &BTreeSet::new());
    assert!(restore(&mut s).is_err());
    frame(&mut s, 149, [true], None);
    assert!(restore(&mut s).is_err());
    frame(&mut s, 150, [true], None);
    restore(&mut s).expect("unlock after full dwell");
    settle(&mut s);
    frame(&mut s, 10, [true; 2], None);
    assert_eq!(
        frame(&mut s, 50, [true; 2], OPEN)
            .status
            .owner()
            .expect("first")
            .frequency_hz,
        A
    );
}

#[test]
fn a_fast_second_lockout_cannot_resurrect_the_first_skipped_carrier() {
    let mut s = single(B);
    frame(&mut s, 10, [true; 2], None);
    let first = frame(&mut s, 50, [true; 2], OPEN)
        .status
        .owner()
        .expect("first");
    s.command(Command::Skip(first)).expect("skip A");
    frame(&mut s, 60, [true; 2], None);
    let second = frame(&mut s, 100, [true; 2], OPEN)
        .status
        .owner()
        .expect("second");
    s.command(Command::Lockout(second)).expect("lock B");
    s.replan(second.visit, [&[A][..]], &BTreeSet::from([B]))
        .expect("return to A");
    settle(&mut s);
    for ms in [10, 99, 100] {
        assert_eq!(
            frame(&mut s, ms, [true], None).status.phase,
            Phase::Searching
        );
    }
    assert_eq!(
        frame(&mut s, 110, [true], None).status.phase,
        Phase::Verifying
    );
}

#[test]
fn skip_survives_a_wrap_into_multiple_windows_without_silencing_neighbors() {
    for (skipped, waiting) in [(A, true), (B, false)] {
        let mut s = single(C);
        let active = [skipped == A, skipped == B, true];
        frame(&mut s, 10, active, None);
        let first = frame(&mut s, 50, active, OPEN)
            .status
            .owner()
            .expect("first");
        assert_eq!(first.frequency_hz, skipped);
        s.command(Command::Skip(first)).expect("skip");
        frame(&mut s, 60, active, None);
        let last = frame(&mut s, 100, active, OPEN)
            .status
            .owner()
            .expect("last");
        assert_eq!(last.frequency_hz, C);
        s.command(Command::Lockout(last)).expect("lock out C");
        s.replan(last.visit, [A, B].chunks(1), &BTreeSet::from([C]))
            .expect("split");
        settle(&mut s);
        let phase = frame(&mut s, 10, [true], None).status.phase;
        if waiting {
            assert_eq!(phase, Phase::Searching);
            frame(&mut s, 99, [true], None);
            assert_eq!(s.status().phase, Phase::Searching);
            frame(&mut s, 100, [true], None);
            settle(&mut s);
            assert_eq!(confirm(&mut s).frequency_hz, B);
        } else {
            assert_eq!(phase, Phase::Verifying);
            assert_eq!(
                frame(&mut s, 50, [true], OPEN)
                    .status
                    .owner()
                    .expect("unskipped")
                    .frequency_hz,
                A
            );
        }
    }
}
