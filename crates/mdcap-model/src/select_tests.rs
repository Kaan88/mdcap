use super::{DragMods, Handle, Hit, Selection, parse_size};
use crate::geom::{Pt, Rect};

fn desktop() -> Rect {
    Rect::new(0, 0, 1920, 1080)
}

fn selection_with(rect: Rect) -> Selection {
    let mut selection = Selection::new(desktop());
    selection.set_rect(Some(rect));
    selection
}

fn drag(start: Pt, end: Pt) -> Selection {
    let mut selection = Selection::new(desktop());
    selection.begin_drag(start);
    selection.drag_to(end, DragMods::default());
    selection.end_drag();
    selection
}

#[test]
fn a_new_selection_has_no_rectangle() {
    let selection = Selection::new(desktop());
    assert_eq!(selection.rect(), None);
    assert_eq!(selection.bounds(), desktop());
}

#[test]
fn a_drag_draws_the_rectangle_between_its_ends() {
    let selection = drag(Pt::new(100, 100), Pt::new(300, 250));
    assert_eq!(selection.rect(), Some(Rect::new(100, 100, 200, 150)));
}

#[test]
fn a_drag_in_every_direction_gives_the_same_rectangle() {
    let bounds = Rect::new(-500, -500, 2000, 2000);
    let cases = [
        (Pt::new(300, 250), Rect::new(100, 100, 200, 150)),
        (Pt::new(-100, 250), Rect::new(-100, 100, 200, 150)),
        (Pt::new(300, -50), Rect::new(100, -50, 200, 150)),
        (Pt::new(-100, -50), Rect::new(-100, -50, 200, 150)),
    ];
    for (corner, expected) in cases {
        let mut selection = Selection::new(bounds);
        selection.begin_drag(Pt::new(100, 100));
        selection.drag_to(corner, DragMods::default());
        selection.end_drag();
        assert_eq!(selection.rect(), Some(expected));
    }
}

#[test]
fn a_click_without_movement_leaves_no_selection() {
    let selection = drag(Pt::new(50, 60), Pt::new(50, 60));
    assert_eq!(selection.rect(), None);
}

#[test]
fn a_drag_is_clamped_to_the_bounds() {
    let selection = drag(Pt::new(1800, 1000), Pt::new(2500, 1500));
    assert_eq!(selection.rect(), Some(Rect::new(1800, 1000, 120, 80)));
}

#[test]
fn a_drag_from_a_point_outside_the_bounds_is_pulled_inside() {
    let selection = drag(Pt::new(-100, -100), Pt::new(50, 40));
    assert_eq!(selection.rect(), Some(Rect::new(0, 0, 50, 40)));
}
#[test]
fn a_desktop_with_a_negative_origin_is_used_as_it_is() {
    let bounds = Rect::new(-1920, -200, 1920, 1080);
    let mut selection = Selection::new(bounds);
    selection.begin_drag(Pt::new(-2000, -100));
    selection.drag_to(Pt::new(-1800, 50), DragMods::default());
    selection.end_drag();
    assert_eq!(selection.rect(), Some(Rect::new(-1920, -100, 120, 150)));
}

#[test]
fn a_square_drag_follows_the_wider_side() {
    let mut selection = Selection::new(desktop());
    selection.begin_drag(Pt::new(100, 100));
    selection.drag_to(
        Pt::new(400, 250),
        DragMods {
            square: true,
            ..DragMods::default()
        },
    );
    assert_eq!(selection.rect(), Some(Rect::new(100, 100, 300, 300)));
}

#[test]
fn a_square_drag_follows_the_taller_side() {
    let mut selection = Selection::new(desktop());
    selection.begin_drag(Pt::new(100, 100));
    selection.drag_to(
        Pt::new(250, 400),
        DragMods {
            square: true,
            ..DragMods::default()
        },
    );
    assert_eq!(selection.rect(), Some(Rect::new(100, 100, 300, 300)));
}

#[test]
fn a_square_drag_up_and_left_grows_away_from_the_anchor() {
    let mut selection = Selection::new(desktop());
    selection.begin_drag(Pt::new(500, 500));
    selection.drag_to(
        Pt::new(300, 400),
        DragMods {
            square: true,
            ..DragMods::default()
        },
    );
    assert_eq!(selection.rect(), Some(Rect::new(300, 300, 200, 200)));
}

#[test]
fn a_square_drag_with_a_zero_axis_extends_right_and_down() {
    let mut selection = Selection::new(desktop());
    selection.begin_drag(Pt::new(100, 100));
    selection.drag_to(
        Pt::new(100, 250),
        DragMods {
            square: true,
            ..DragMods::default()
        },
    );
    assert_eq!(selection.rect(), Some(Rect::new(100, 100, 150, 150)));
}

#[test]
fn a_square_drag_that_reaches_the_edge_shrinks_to_the_largest_square_that_fits() {
    let mut selection = Selection::new(desktop());
    selection.begin_drag(Pt::new(1800, 1000));
    selection.drag_to(
        Pt::new(2500, 1200),
        DragMods {
            square: true,
            ..DragMods::default()
        },
    );
    assert_eq!(selection.rect(), Some(Rect::new(1800, 1000, 80, 80)));
}

#[test]
fn a_square_drag_keeps_its_square_at_every_edge() {
    let cases = [
        // The wider side is cut by the room left below the anchor.
        (
            Pt::new(1800, 1000),
            Pt::new(2500, 1200),
            Rect::new(1800, 1000, 80, 80),
        ),
        // The wider side is cut by the room left of the anchor.
        (
            Pt::new(100, 200),
            Pt::new(-50, 400),
            Rect::new(0, 200, 100, 100),
        ),
        // The wider side is cut by the room above the anchor.
        (
            Pt::new(500, 50),
            Pt::new(600, -100),
            Rect::new(500, 0, 50, 50),
        ),
        // A square that fits is not changed.
        (Pt::new(10, 10), Pt::new(20, 20), Rect::new(10, 10, 10, 10)),
    ];
    for (anchor, to, expected) in cases {
        let mut selection = Selection::new(desktop());
        selection.begin_drag(anchor);
        selection.drag_to(
            to,
            DragMods {
                square: true,
                ..DragMods::default()
            },
        );
        assert_eq!(selection.rect(), Some(expected), "{anchor:?} to {to:?}");
    }
}

#[test]
fn a_square_drag_from_outside_the_bounds_stays_square() {
    let mut selection = Selection::new(desktop());
    selection.begin_drag(Pt::new(-100, -100));
    selection.drag_to(
        Pt::new(50, 40),
        DragMods {
            square: true,
            ..DragMods::default()
        },
    );
    assert_eq!(selection.rect(), Some(Rect::new(0, 0, 50, 50)));
}

#[test]
fn a_square_drag_with_no_room_at_all_is_empty_and_then_dropped() {
    let mut selection = Selection::new(desktop());
    selection.begin_drag(Pt::new(2500, 100));
    selection.drag_to(
        Pt::new(2600, 200),
        DragMods {
            square: true,
            ..DragMods::default()
        },
    );
    assert_eq!(selection.rect(), Some(Rect::new(1920, 100, 0, 0)));
    selection.end_drag();
    assert_eq!(selection.rect(), None);
}

#[test]
fn moving_a_new_rectangle_shifts_its_anchor_and_releasing_it_resizes_from_there() {
    let mut selection = Selection::new(desktop());
    selection.begin_drag(Pt::new(100, 100));
    selection.drag_to(Pt::new(200, 180), DragMods::default());
    assert_eq!(selection.rect(), Some(Rect::new(100, 100, 100, 80)));

    selection.drag_to(
        Pt::new(300, 280),
        DragMods {
            move_whole: true,
            ..DragMods::default()
        },
    );
    assert_eq!(selection.rect(), Some(Rect::new(200, 200, 100, 80)));

    selection.drag_to(Pt::new(350, 330), DragMods::default());
    assert_eq!(selection.rect(), Some(Rect::new(200, 200, 150, 130)));
}

#[test]
fn moving_a_new_rectangle_before_any_was_drawn_still_draws_one() {
    let mut selection = Selection::new(desktop());
    selection.begin_drag(Pt::new(100, 100));
    selection.drag_to(
        Pt::new(300, 250),
        DragMods {
            move_whole: true,
            ..DragMods::default()
        },
    );
    assert_eq!(selection.rect(), Some(Rect::new(100, 100, 200, 150)));
}

#[test]
fn moving_a_new_rectangle_keeps_it_square_when_shift_is_held() {
    let mut selection = Selection::new(desktop());
    selection.begin_drag(Pt::new(100, 100));
    selection.drag_to(Pt::new(200, 200), DragMods::default());
    selection.drag_to(
        Pt::new(250, 250),
        DragMods {
            square: true,
            move_whole: true,
        },
    );
    assert_eq!(selection.rect(), Some(Rect::new(150, 150, 100, 100)));
}

#[test]
fn moving_the_whole_selection_translates_it() {
    let mut selection = selection_with(Rect::new(100, 100, 200, 150));
    selection.begin_drag(Pt::new(150, 150));
    selection.drag_to(
        Pt::new(250, 300),
        DragMods {
            move_whole: true,
            ..DragMods::default()
        },
    );
    selection.end_drag();
    assert_eq!(selection.rect(), Some(Rect::new(200, 250, 200, 150)));
}

#[test]
fn moving_the_whole_selection_keeps_its_size_at_each_edge() {
    let mut selection = selection_with(Rect::new(100, 100, 200, 150));
    for (dx, dy) in [(-1000, 0), (1000, 0), (0, -1000), (0, 1000)] {
        selection.begin_drag(Pt::new(200, 200));
        selection.drag_to(
            Pt::new(200 + dx, 200 + dy),
            DragMods {
                move_whole: true,
                ..DragMods::default()
            },
        );
        let rect = selection.rect().expect("a selection");
        assert_eq!((rect.w, rect.h), (200, 150));
        assert!(rect.x >= 0 && rect.y >= 0);
        assert!(rect.right() <= 1920 && rect.bottom() <= 1080);
    }
}

#[test]
fn moving_with_nothing_chosen_draws_a_rectangle_instead() {
    let mut selection = Selection::new(desktop());
    selection.begin_drag(Pt::new(100, 100));
    selection.drag_to(
        Pt::new(300, 250),
        DragMods {
            move_whole: true,
            ..DragMods::default()
        },
    );
    assert_eq!(selection.rect(), Some(Rect::new(100, 100, 200, 150)));
}

#[test]
fn a_drag_without_its_begin_does_nothing() {
    let mut selection = selection_with(Rect::new(10, 10, 50, 50));
    selection.drag_to(Pt::new(500, 500), DragMods::default());
    assert_eq!(selection.rect(), Some(Rect::new(10, 10, 50, 50)));
}

#[test]
fn nudge_moves_the_selection() {
    let mut selection = selection_with(Rect::new(100, 100, 200, 150));
    selection.nudge(-10, 20);
    assert_eq!(selection.rect(), Some(Rect::new(90, 120, 200, 150)));
}

#[test]
fn nudge_stops_at_every_side() {
    let mut selection = selection_with(Rect::new(100, 100, 200, 150));
    selection.nudge(-1000, 0);
    assert_eq!(selection.rect(), Some(Rect::new(0, 100, 200, 150)));
    selection.nudge(0, -1000);
    assert_eq!(selection.rect(), Some(Rect::new(0, 0, 200, 150)));
    selection.nudge(10000, 0);
    assert_eq!(selection.rect(), Some(Rect::new(1720, 0, 200, 150)));
    selection.nudge(0, 10000);
    assert_eq!(selection.rect(), Some(Rect::new(1720, 930, 200, 150)));
}

#[test]
fn nudge_without_a_selection_does_nothing() {
    let mut selection = Selection::new(desktop());
    selection.nudge(5, 5);
    assert_eq!(selection.rect(), None);
}

#[test]
fn resize_grows_the_right_and_bottom_edges() {
    let mut selection = selection_with(Rect::new(100, 100, 200, 150));
    selection.resize(50, 25);
    assert_eq!(selection.rect(), Some(Rect::new(100, 100, 250, 175)));
}

#[test]
fn resize_never_goes_below_one_pixel() {
    let mut selection = selection_with(Rect::new(100, 100, 200, 150));
    selection.resize(-1000, -1000);
    assert_eq!(selection.rect(), Some(Rect::new(100, 100, 1, 1)));
}

#[test]
fn resize_stops_at_the_bounds() {
    let mut selection = selection_with(Rect::new(1700, 1000, 200, 70));
    selection.resize(1000, 1000);
    assert_eq!(selection.rect(), Some(Rect::new(1700, 1000, 220, 80)));
}

#[test]
fn resize_without_a_selection_does_nothing() {
    let mut selection = Selection::new(desktop());
    selection.resize(10, 10);
    assert_eq!(selection.rect(), None);
}

#[test]
fn set_size_keeps_the_top_left_corner() {
    let mut selection = selection_with(Rect::new(300, 200, 10, 10));
    selection.set_size(1280, 720);
    assert_eq!(selection.rect(), Some(Rect::new(300, 200, 1280, 720)));
}

#[test]
fn set_size_is_cut_at_the_bounds() {
    let mut selection = selection_with(Rect::new(1000, 500, 10, 10));
    selection.set_size(1280, 720);
    assert_eq!(selection.rect(), Some(Rect::new(1000, 500, 920, 580)));
}

#[test]
fn set_size_has_a_floor_of_one_pixel() {
    let mut selection = selection_with(Rect::new(100, 100, 50, 50));
    selection.set_size(0, -3);
    assert_eq!(selection.rect(), Some(Rect::new(100, 100, 1, 1)));
}

#[test]
fn set_size_without_a_selection_does_nothing() {
    let mut selection = Selection::new(desktop());
    selection.set_size(100, 100);
    assert_eq!(selection.rect(), None);
}

#[test]
fn dragging_the_east_handle_moves_only_the_right_edge() {
    let mut selection = selection_with(Rect::new(100, 100, 200, 150));
    selection.resize_handle(Handle::E, Pt::new(400, 999));
    assert_eq!(selection.rect(), Some(Rect::new(100, 100, 300, 150)));
}

#[test]
fn dragging_the_west_handle_moves_only_the_left_edge() {
    let mut selection = selection_with(Rect::new(100, 100, 200, 150));
    selection.resize_handle(Handle::W, Pt::new(50, 0));
    assert_eq!(selection.rect(), Some(Rect::new(50, 100, 250, 150)));
}

#[test]
fn dragging_the_north_handle_moves_only_the_top_edge() {
    let mut selection = selection_with(Rect::new(100, 100, 200, 150));
    selection.resize_handle(Handle::N, Pt::new(0, 40));
    assert_eq!(selection.rect(), Some(Rect::new(100, 40, 200, 210)));
}

#[test]
fn dragging_the_south_handle_moves_only_the_bottom_edge() {
    let mut selection = selection_with(Rect::new(100, 100, 200, 150));
    selection.resize_handle(Handle::S, Pt::new(0, 400));
    assert_eq!(selection.rect(), Some(Rect::new(100, 100, 200, 300)));
}

#[test]
fn every_corner_handle_moves_its_two_edges() {
    let cases = [
        (Handle::NW, Pt::new(50, 40), Rect::new(50, 40, 250, 210)),
        (Handle::NE, Pt::new(400, 40), Rect::new(100, 40, 300, 210)),
        (Handle::SW, Pt::new(50, 400), Rect::new(50, 100, 250, 300)),
        (Handle::SE, Pt::new(400, 400), Rect::new(100, 100, 300, 300)),
    ];
    for (handle, to, expected) in cases {
        let mut selection = selection_with(Rect::new(100, 100, 200, 150));
        selection.resize_handle(handle, to);
        assert_eq!(selection.rect(), Some(expected), "{handle:?}");
    }
}

#[test]
fn dragging_an_edge_past_its_opposite_flips_every_handle() {
    let cases = [
        (Handle::W, Pt::new(400, 0), Rect::new(300, 100, 100, 150)),
        (Handle::E, Pt::new(50, 0), Rect::new(50, 100, 50, 150)),
        (Handle::N, Pt::new(0, 400), Rect::new(100, 250, 200, 150)),
        (Handle::S, Pt::new(0, 50), Rect::new(100, 50, 200, 50)),
        (Handle::NW, Pt::new(400, 400), Rect::new(300, 250, 100, 150)),
        (Handle::NE, Pt::new(50, 400), Rect::new(50, 250, 50, 150)),
        (Handle::SW, Pt::new(400, 50), Rect::new(300, 50, 100, 50)),
        (Handle::SE, Pt::new(50, 50), Rect::new(50, 50, 50, 50)),
    ];
    for (handle, to, expected) in cases {
        let mut selection = selection_with(Rect::new(100, 100, 200, 150));
        selection.resize_handle(handle, to);
        assert_eq!(selection.rect(), Some(expected), "{handle:?}");
    }
}

#[test]
fn a_handle_drag_is_clamped_to_the_bounds() {
    let mut selection = selection_with(Rect::new(100, 100, 200, 150));
    selection.resize_handle(Handle::NW, Pt::new(-100, -100));
    assert_eq!(selection.rect(), Some(Rect::new(0, 0, 300, 250)));
    selection.resize_handle(Handle::SE, Pt::new(5000, 5000));
    assert_eq!(selection.rect(), Some(Rect::new(0, 0, 1920, 1080)));
}

#[test]
fn a_continuing_handle_drag_keeps_the_original_opposite_edge_after_a_flip() {
    let mut selection = selection_with(Rect::new(100, 100, 200, 150));
    selection.begin_handle_drag(Handle::W);
    selection.drag_handle(Pt::new(400, 0));
    assert_eq!(selection.rect(), Some(Rect::new(300, 100, 100, 150)));
    selection.drag_handle(Pt::new(200, 0));
    assert_eq!(selection.rect(), Some(Rect::new(200, 100, 100, 150)));
    selection.end_handle_drag();
}

#[test]
fn a_handle_drag_without_its_begin_does_nothing() {
    let mut selection = selection_with(Rect::new(100, 100, 200, 150));
    selection.drag_handle(Pt::new(500, 500));
    assert_eq!(selection.rect(), Some(Rect::new(100, 100, 200, 150)));
}

#[test]
fn beginning_a_handle_drag_with_nothing_chosen_does_nothing() {
    let mut selection = Selection::new(desktop());
    selection.begin_handle_drag(Handle::SE);
    selection.drag_handle(Pt::new(100, 100));
    assert_eq!(selection.rect(), None);
}

#[test]
fn ending_the_drag_also_ends_a_handle_drag() {
    let mut selection = selection_with(Rect::new(100, 100, 200, 150));
    selection.begin_handle_drag(Handle::SE);
    selection.end_drag();
    selection.drag_handle(Pt::new(500, 500));
    assert_eq!(selection.rect(), Some(Rect::new(100, 100, 200, 150)));
}

#[test]
fn a_handle_drag_without_a_selection_does_nothing() {
    let mut selection = Selection::new(desktop());
    selection.resize_handle(Handle::SE, Pt::new(10, 10));
    assert_eq!(selection.rect(), None);
}

#[test]
fn a_handle_dragged_onto_the_opposite_edge_leaves_one_pixel() {
    let cases = [
        (Handle::W, Pt::new(300, 0), Rect::new(299, 100, 1, 150)),
        (Handle::E, Pt::new(100, 0), Rect::new(100, 100, 1, 150)),
        (Handle::N, Pt::new(0, 250), Rect::new(100, 249, 200, 1)),
        (Handle::S, Pt::new(0, 100), Rect::new(100, 100, 200, 1)),
    ];
    for (handle, to, expected) in cases {
        let mut selection = selection_with(Rect::new(100, 100, 200, 150));
        selection.resize_handle(handle, to);
        assert_eq!(selection.rect(), Some(expected), "{handle:?}");
    }
}

#[test]
fn a_corner_handle_dragged_onto_its_opposite_corner_leaves_one_pixel() {
    let cases = [
        (Handle::NW, Pt::new(300, 250), Rect::new(299, 249, 1, 1)),
        (Handle::NE, Pt::new(100, 250), Rect::new(100, 249, 1, 1)),
        (Handle::SW, Pt::new(300, 100), Rect::new(299, 100, 1, 1)),
        (Handle::SE, Pt::new(100, 100), Rect::new(100, 100, 1, 1)),
    ];
    for (handle, to, expected) in cases {
        let mut selection = selection_with(Rect::new(100, 100, 200, 150));
        selection.resize_handle(handle, to);
        assert_eq!(selection.rect(), Some(expected), "{handle:?}");
    }
}

#[test]
fn dragging_an_edge_back_from_its_opposite_grows_again() {
    let mut selection = selection_with(Rect::new(100, 100, 200, 150));
    selection.begin_handle_drag(Handle::W);
    selection.drag_handle(Pt::new(300, 0));
    assert_eq!(selection.rect(), Some(Rect::new(299, 100, 1, 150)));
    selection.drag_handle(Pt::new(250, 0));
    assert_eq!(selection.rect(), Some(Rect::new(250, 100, 50, 150)));
    selection.end_handle_drag();
}

#[test]
fn resize_and_set_size_leave_a_pixel_when_the_selection_sits_just_past_the_edge() {
    let mut selection = Selection::new(desktop());
    selection.begin_drag(Pt::new(2500, 500));
    selection.drag_to(Pt::new(2500, 500), DragMods::default());
    assert_eq!(selection.rect(), Some(Rect::new(1920, 500, 0, 0)));
    selection.resize(-5, -5);
    assert_eq!(selection.rect(), Some(Rect::new(1919, 500, 1, 1)));

    let mut selection = Selection::new(desktop());
    selection.begin_drag(Pt::new(2500, 500));
    selection.drag_to(Pt::new(2500, 500), DragMods::default());
    selection.set_size(100, 100);
    assert_eq!(selection.rect(), Some(Rect::new(1919, 500, 1, 1)));
}

#[test]
fn hit_finds_each_corner() {
    let selection = selection_with(Rect::new(100, 100, 200, 150));
    let cases = [
        (Pt::new(100, 100), Handle::NW),
        (Pt::new(300, 100), Handle::NE),
        (Pt::new(100, 250), Handle::SW),
        (Pt::new(300, 250), Handle::SE),
    ];
    for (at, handle) in cases {
        assert_eq!(selection.hit(at, 5), Hit::Handle(handle));
    }
}

#[test]
fn hit_finds_each_edge() {
    let selection = selection_with(Rect::new(100, 100, 200, 150));
    let cases = [
        (Pt::new(200, 100), Handle::N),
        (Pt::new(200, 250), Handle::S),
        (Pt::new(100, 175), Handle::W),
        (Pt::new(300, 175), Handle::E),
    ];
    for (at, handle) in cases {
        assert_eq!(selection.hit(at, 5), Hit::Handle(handle));
    }
}

#[test]
fn hit_calls_the_middle_inside() {
    let selection = selection_with(Rect::new(100, 100, 200, 150));
    assert_eq!(selection.hit(Pt::new(200, 180), 5), Hit::Inside);
}

#[test]
fn hit_counts_just_outside_the_border_as_the_handle() {
    let selection = selection_with(Rect::new(100, 100, 200, 150));
    assert_eq!(selection.hit(Pt::new(120, 97), 5), Hit::Handle(Handle::N));
    assert_eq!(selection.hit(Pt::new(95, 175), 5), Hit::Handle(Handle::W));
}

#[test]
fn hit_beyond_the_grip_is_outside() {
    let selection = selection_with(Rect::new(100, 100, 200, 150));
    assert_eq!(selection.hit(Pt::new(100, 95), 5), Hit::Handle(Handle::NW));
    assert_eq!(selection.hit(Pt::new(100, 94), 5), Hit::Outside);
    assert_eq!(selection.hit(Pt::new(50, 175), 5), Hit::Outside);
}

#[test]
fn hit_with_a_zero_grip_still_finds_the_border_itself() {
    let selection = selection_with(Rect::new(100, 100, 200, 150));
    assert_eq!(selection.hit(Pt::new(100, 175), 0), Hit::Handle(Handle::W));
    assert_eq!(selection.hit(Pt::new(99, 175), 0), Hit::Outside);
    assert_eq!(selection.hit(Pt::new(101, 175), 0), Hit::Inside);
}

#[test]
fn hit_in_a_tiny_rectangle_picks_the_nearer_border() {
    let selection = selection_with(Rect::new(100, 100, 4, 4));
    assert_eq!(
        selection.hit(Pt::new(100, 100), 10),
        Hit::Handle(Handle::NW)
    );
    assert_eq!(
        selection.hit(Pt::new(103, 100), 10),
        Hit::Handle(Handle::NE)
    );
    assert_eq!(
        selection.hit(Pt::new(100, 103), 10),
        Hit::Handle(Handle::SW)
    );
    assert_eq!(
        selection.hit(Pt::new(101, 101), 10),
        Hit::Handle(Handle::NW)
    );
}

#[test]
fn hit_without_a_selection_is_outside() {
    let selection = Selection::new(desktop());
    assert_eq!(selection.hit(Pt::new(0, 0), 5), Hit::Outside);
}

#[test]
fn hit_works_on_a_desktop_with_a_negative_origin() {
    let bounds = Rect::new(-1920, -100, 1920, 1080);
    let mut selection = Selection::new(bounds);
    selection.set_rect(Some(Rect::new(-1920, -100, 400, 300)));
    assert_eq!(
        selection.hit(Pt::new(-1920, -100), 4),
        Hit::Handle(Handle::NW)
    );
    assert_eq!(selection.hit(Pt::new(-1720, -50), 4), Hit::Inside);
}

#[test]
fn set_rect_clamps_and_drops_an_empty_rectangle() {
    let mut selection = Selection::new(desktop());
    selection.set_rect(Some(Rect::new(-50, -50, 100, 100)));
    assert_eq!(selection.rect(), Some(Rect::new(0, 0, 100, 100)));
    selection.set_rect(Some(Rect::new(10, 10, 0, 0)));
    assert_eq!(selection.rect(), None);
    selection.set_rect(None);
    assert_eq!(selection.rect(), None);
}

#[test]
fn clear_forgets_the_selection_and_the_drag() {
    let mut selection = selection_with(Rect::new(10, 10, 20, 20));
    selection.begin_drag(Pt::new(15, 15));
    selection.clear();
    assert_eq!(selection.rect(), None);
    selection.drag_to(Pt::new(100, 100), DragMods::default());
    assert_eq!(selection.rect(), None);
}

#[test]
fn parse_size_takes_the_usual_forms() {
    assert_eq!(parse_size("1280x720"), Some((1280, 720)));
    assert_eq!(parse_size("1280X720"), Some((1280, 720)));
    assert_eq!(parse_size("1280×720"), Some((1280, 720)));
    assert_eq!(parse_size(" 1280 x 720 "), Some((1280, 720)));
    assert_eq!(parse_size("1x1"), Some((1, 1)));
    assert_eq!(parse_size("65535x65535"), Some((65535, 65535)));
}

#[test]
fn parse_size_rejects_zero_and_too_large() {
    assert_eq!(parse_size("0x720"), None);
    assert_eq!(parse_size("1280x0"), None);
    assert_eq!(parse_size("65536x720"), None);
    assert_eq!(parse_size("1280x65536"), None);
}

#[test]
fn parse_size_rejects_bad_text() {
    for text in [
        "",
        "1280",
        "x720",
        "1280x",
        "1280xx720",
        "1280*720",
        "12.5x720",
        "+1280x720",
        "-1280x720",
        "1280x 720x",
        "abcx720",
        "1280x7 20",
        "1280 x 720 x",
    ] {
        assert_eq!(parse_size(text), None, "{text:?}");
    }
}

#[test]
fn a_shaped_drag_keeps_its_ratio_in_every_direction_and_at_the_edges() {
    let bounds = Rect::new(-1000, 0, 2000, 1000);
    for (to, expected) in [
        (Pt::new(320, 300), Rect::new(0, 200, 320, 180)),
        (Pt::new(-160, 210), Rect::new(-160, 200, 160, 90)),
        (Pt::new(10, 110), Rect::new(0, 110, 160, 90)),
        // 200 px of room above the anchor: the width is what fits that height.
        (Pt::new(-900, -500), Rect::new(-355, 0, 355, 200)),
    ] {
        let mut selection = Selection::new(bounds);
        selection.begin_shaped_drag(Pt::new(0, 200), (16, 9));
        selection.drag_to(to, DragMods::default());
        selection.end_drag();
        assert_eq!(selection.rect(), Some(expected), "{to:?}");
        assert_eq!(selection.aspect(), Some((16, 9)));
    }
}

#[test]
fn a_placed_shape_is_kept_by_its_handles_until_it_gets_another() {
    let bounds = Rect::new(0, 0, 4000, 3000);
    let mut selection = Selection::new(bounds);
    selection.place(Rect::new(1000, 1000, 320, 180), Some((16, 9)));
    for (handle, to, expected) in [
        (
            Handle::SE,
            Pt::new(1640, 1100),
            Rect::new(1000, 1000, 640, 360),
        ),
        (
            Handle::NW,
            Pt::new(1320, 1200),
            Rect::new(1320, 1180, 320, 180),
        ),
        (Handle::E, Pt::new(1480, 5), Rect::new(1320, 1180, 160, 90)),
        (Handle::W, Pt::new(1160, 5), Rect::new(1160, 1180, 320, 180)),
        (Handle::S, Pt::new(5, 1270), Rect::new(1160, 1180, 160, 90)),
        (Handle::N, Pt::new(5, 1090), Rect::new(1160, 1090, 320, 180)),
    ] {
        let before = selection.rect().unwrap();
        selection.resize_handle(handle, to);
        let got = selection.rect().unwrap();
        assert_eq!(
            (got.w, got.h),
            (expected.w, expected.h),
            "{handle:?} from {before:?}"
        );
        assert_eq!((got.x, got.y), (expected.x, expected.y), "{handle:?}");
    }
    // On its own fixed corner a handle leaves what was there.
    let before = selection.rect();
    let corner = before.unwrap();
    selection.resize_handle(Handle::SE, Pt::new(corner.x, corner.y));
    assert_eq!(selection.rect(), before);

    selection.nudge(3, 4);
    assert_eq!(selection.aspect(), Some((16, 9)));
    for change in [
        (|s: &mut Selection| s.resize(1, 0)) as fn(&mut Selection),
        |s| s.set_size(50, 50),
        |s| s.set_rect(Some(Rect::new(1, 1, 9, 9))),
        |s| s.clear(),
        |s| {
            s.begin_drag(Pt::new(5, 5));
            s.drag_to(Pt::new(50, 90), DragMods::default());
        },
    ] {
        let mut selection = selection;
        change(&mut selection);
        assert_eq!(selection.aspect(), None);
    }
    selection.place(Rect::default(), Some((1, 1)));
    assert_eq!((selection.rect(), selection.aspect()), (None, None));
}

#[test]
fn moving_a_placed_shape_whole_keeps_it() {
    let mut selection = Selection::new(Rect::new(0, 0, 1000, 1000));
    selection.place(Rect::new(10, 10, 40, 30), Some((4, 3)));
    selection.begin_drag(Pt::new(20, 20));
    selection.drag_to(Pt::new(120, 20), DragMods::new(false, true));
    selection.end_drag();
    assert_eq!(selection.rect(), Some(Rect::new(110, 10, 40, 30)));
    assert_eq!(selection.aspect(), Some((4, 3)));
}
