use super::*;

const S: i64 = 10_000_000;

fn r(start: i64, end: i64) -> Range {
    Range { start, end }
}

fn trim() -> Trim {
    Trim::new(10 * S, None)
}

#[test]
fn a_new_trim_keeps_everything_and_saved_pieces_are_clamped_and_joined() {
    assert!(trim().is_full());
    assert_eq!(trim().saved(), None);
    assert_eq!(trim().holes(), vec![]);
    let t = Trim::with_kept(
        10 * S,
        &[
            r(8 * S, 99 * S),
            r(-5, S),
            r(S / 2, 2 * S),
            r(11 * S, 12 * S),
        ],
    );
    assert_eq!(t.kept(), [r(0, 2 * S), r(8 * S, 10 * S)]);
    assert_eq!(t.range(), r(0, 10 * S));
    assert_eq!(t.holes(), vec![r(2 * S, 8 * S)]);
    assert!(!t.is_full());
    assert_eq!(t.kept_len(), 4 * S);
    // Nothing left after clamping keeps the whole clip.
    assert!(Trim::with_kept(10 * S, &[r(11 * S, 12 * S)]).is_full());
    assert!(Trim::with_kept(0, &[]).is_full());
}

#[test]
fn marking_and_cutting_a_piece_from_the_middle() {
    let mut t = trim();
    assert!(!t.cut_marked(), "nothing marked");
    t.set_mark(Handle::End, 6 * S);
    assert_eq!(t.marked(), None);
    t.set_mark(Handle::Start, 4 * S);
    assert_eq!(t.marked(), Some(r(4 * S, 6 * S)));
    assert!(t.cut_marked());
    assert_eq!(t.kept(), [r(0, 4 * S), r(6 * S, 10 * S)]);
    assert_eq!(t.marks(), (None, None), "a cut clears the marks");
    assert_eq!(t.saved(), Some(vec![r(0, 4 * S), r(6 * S, 10 * S)]));
    // The outer edges do not move for a cut in the middle.
    assert_eq!(t.range(), r(0, 10 * S));
    // A second cut overlapping the first widens the gap.
    assert!(t.cut(r(5 * S, 7 * S)));
    assert_eq!(t.kept(), [r(0, 4 * S), r(7 * S, 10 * S)]);
    // A cut across a gap splits nothing that is not kept.
    assert!(t.cut(r(S, 2 * S)));
    assert_eq!(t.kept(), [r(0, S), r(2 * S, 4 * S), r(7 * S, 10 * S)]);
    // A cut at an edge moves the edge.
    assert!(t.cut(r(9 * S, 10 * S)));
    assert_eq!(t.range(), r(0, 9 * S));
    // A cut of nothing kept is no edit.
    assert!(!t.cut(r(5 * S, 6 * S)));
    assert!(!t.cut(r(3 * S, 3 * S)));
}

#[test]
fn a_cut_never_leaves_less_than_the_minimum_kept() {
    let mut t = trim();
    assert!(!t.cut(r(0, 10 * S)));
    assert!(!t.cut(r(MIN_SPAN / 2, 10 * S)));
    assert!(t.cut(r(MIN_SPAN, 10 * S)));
    assert_eq!(t.kept(), [r(0, MIN_SPAN)]);
}

#[test]
fn cuts_undo_and_redo_one_step_at_a_time() {
    let mut t = trim();
    t.cut(r(2 * S, 3 * S));
    t.cut(r(5 * S, 6 * S));
    assert!(t.undo());
    assert_eq!(t.kept(), [r(0, 2 * S), r(3 * S, 10 * S)]);
    assert!(t.undo());
    assert!(t.is_full());
    assert!(!t.undo());
    assert!(t.redo());
    assert!(t.redo());
    assert_eq!(t.holes(), vec![r(2 * S, 3 * S), r(5 * S, 6 * S)]);
    assert!(t.undo());
    t.set_in(S);
    assert!(!t.redo(), "a new edit forgets what undo took");
}

#[test]
fn restore_puts_back_the_cut_piece_at_a_position() {
    let mut t = Trim::with_kept(10 * S, &[r(0, 2 * S), r(4 * S, 6 * S), r(8 * S, 10 * S)]);
    assert!(!t.restore(S), "in a kept piece");
    assert!(!t.restore(4 * S), "at the start of a kept piece");
    assert!(t.restore(7 * S));
    assert_eq!(t.kept(), [r(0, 2 * S), r(4 * S, 10 * S)]);
    assert!(t.restore(2 * S));
    assert!(t.is_full());
    assert!(t.undo());
    assert_eq!(t.kept(), [r(0, 2 * S), r(4 * S, 10 * S)]);
}

#[test]
fn edges_keep_the_gaps_between_them_and_put_back_those_they_pass() {
    let mut t = Trim::with_kept(10 * S, &[r(S, 3 * S), r(5 * S, 7 * S), r(8 * S, 9 * S)]);
    // An in point inside a kept piece leaves the gaps after it.
    assert!(t.set_in(2 * S));
    assert_eq!(
        t.kept(),
        [r(2 * S, 3 * S), r(5 * S, 7 * S), r(8 * S, 9 * S)]
    );
    // An in point inside a gap starts there: the rest of that gap is kept again.
    assert!(t.set_in(4 * S));
    assert_eq!(t.kept(), [r(4 * S, 7 * S), r(8 * S, 9 * S)]);
    // An out point past the end keeps the last gap and stretches the last piece.
    assert!(t.set_out(10 * S));
    assert_eq!(t.kept(), [r(4 * S, 7 * S), r(8 * S, 10 * S)]);
    // An out point inside a gap ends there.
    assert!(t.set_out(15 * S / 2));
    assert_eq!(t.kept(), [r(4 * S, 15 * S / 2)]);
    // Crossing the other edge resets it to the clip's edge, as for one range.
    assert!(t.set_in(9 * S));
    assert_eq!(t.kept(), [r(9 * S, 10 * S)]);
}

#[test]
fn a_drag_over_a_gap_puts_it_back_and_dragging_back_cuts_it_again() {
    let mut t = Trim::with_kept(10 * S, &[r(0, 2 * S), r(4 * S, 6 * S), r(8 * S, 10 * S)]);
    t.begin_drag();
    // Ending inside the first gap keeps the start of that gap.
    t.drag(Handle::End, 3 * S, None);
    assert_eq!(t.kept(), [r(0, 3 * S)]);
    t.drag(Handle::End, 10 * S, None);
    assert_eq!(t.kept(), [r(0, 2 * S), r(4 * S, 6 * S), r(8 * S, 10 * S)]);
    assert!(!t.end_drag(), "back where it began");
    t.begin_drag();
    t.drag(Handle::Start, 5 * S, None);
    assert_eq!(t.kept(), [r(5 * S, 6 * S), r(8 * S, 10 * S)]);
    assert!(!t.cut(r(8 * S, 9 * S)), "no cut during a drag");
    assert!(t.end_drag());
    assert!(t.undo());
    assert_eq!(t.kept(), [r(0, 2 * S), r(4 * S, 6 * S), r(8 * S, 10 * S)]);
}

#[test]
fn playback_skips_gaps_and_knows_what_is_kept() {
    let t = Trim::with_kept(10 * S, &[r(S, 2 * S), r(4 * S, 6 * S), r(8 * S, 9 * S)]);
    for (pts, keeps, resume) in [
        (0, false, None),
        (S, true, None),
        (2 * S - 1, true, None),
        (2 * S, false, Some(4 * S)),
        (3 * S, false, Some(4 * S)),
        (4 * S, true, None),
        (7 * S, false, Some(8 * S)),
        (9 * S, false, None),
        (10 * S, false, None),
    ] {
        assert_eq!(t.keeps(pts), keeps, "{pts}");
        assert_eq!(t.resume_at(pts), resume, "{pts}");
    }
}

#[test]
fn marks_are_clamped_and_are_not_edits() {
    let mut t = trim();
    t.set_mark(Handle::Start, -S);
    t.set_mark(Handle::End, 99 * S);
    assert_eq!(t.marked(), Some(r(0, 10 * S)));
    assert!(!t.undo());
    t.set_mark(Handle::Start, 10 * S);
    assert_eq!(t.marked(), None, "start at or after the end marks nothing");
    t.clear_marks();
    assert_eq!(t.marks(), (None, None));
}

#[test]
fn one_piece_is_written_as_version_1_and_several_as_version_2() {
    let one = [r(12_000_000, 56_000_000)];
    assert_eq!(render(&one), "mdcap-cuts 1\nkeep 12000000 56000000\n");
    assert_eq!(parse(&render(&one)), Ok(one.to_vec()));
    let many = [r(0, 10), r(20, 30), r(40, 50)];
    assert_eq!(
        render(&many),
        "mdcap-cuts 2\nkeep 0 10\nkeep 20 30\nkeep 40 50\n"
    );
    assert_eq!(parse(&render(&many)), Ok(many.to_vec()));
    // Version 2 also holds a single piece, and hand edits are read in order, joined.
    assert_eq!(
        parse("# note\r\nmdcap-cuts 2\r\n keep 40 50 \r\nkeep 0 10\n\nkeep 5 20\nkeep 20 25\n"),
        Ok(vec![r(0, 25), r(40, 50)])
    );
}

#[test]
fn bad_cuts_text_is_rejected() {
    for bad in [
        "",
        "# only a comment\n",
        "mdcap-cuts 3\nkeep 1 2\n",
        "mdcap-cuts 1\n",
        "mdcap-cuts 2\n",
        "mdcap-cuts 1\nkeep 1 2\nkeep 3 4\n",
        "mdcap-cuts 2\nkeep 1 2\nkept 3 4\n",
        "mdcap-cuts 2\nkeep 1 2\nkeep 4 3\n",
        "mdcap-cuts 2\nkeep -1 2\n",
        "mdcap-cuts 2\nkeep 1 x\n",
        "mdcap-cuts 2\nkeep 1 2 3\n",
    ] {
        assert!(parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn normalize_orders_and_joins() {
    assert_eq!(
        normalize(&[r(5, 6), r(1, 2), r(2, 3), r(4, 4), r(0, 1), r(5, 9)]),
        vec![r(0, 3), r(5, 9)]
    );
    assert_eq!(normalize(&[]), vec![]);
}
