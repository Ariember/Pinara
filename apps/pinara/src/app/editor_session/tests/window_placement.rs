use super::*;

const LEFT: &str = "26d87838-2057-4908-9334-27c5ef4c64b0";
const RIGHT: &str = "b89e4a8b-b38f-4b34-a011-f9b0b67c7444";

fn rect(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
}

#[test]
fn ordinary_and_maximized_geometry_preserve_the_restore_rectangle() {
    let bounds = rect(-1600., -200., 1200., 800.);
    let displays = [(Some(LEFT.into()), rect(-1920., -300., 1920., 1080.))];
    for original in [
        WindowBounds::Windowed(bounds),
        WindowBounds::Maximized(bounds),
    ] {
        let saved = from_bounds(original, Some(LEFT.into())).unwrap();
        assert_eq!(saved.position, [-1600, -200]);
        assert_eq!(saved.size, [1200, 800]);
        assert_eq!(restore(&saved, &displays), Some((original, 0)));
    }
}

#[test]
fn fullscreen_and_nonfinite_or_empty_geometry_are_not_recorded() {
    assert!(from_bounds(WindowBounds::Fullscreen(rect(0., 0., 1920., 1080.)), None).is_none());
    for bounds in [
        rect(f32::NAN, 0., 1000., 800.),
        rect(0., f32::INFINITY, 1000., 800.),
        rect(0., 0., -100., 800.),
        rect(0., 0., 1000., 0.),
        rect(0., 0., 1000., 40_000.),
    ] {
        assert!(from_bounds(WindowBounds::Windowed(bounds), None).is_none());
    }
}

#[test]
fn remembered_display_wins_when_logical_display_areas_overlap() {
    let bounds = rect(100., 100., 900., 600.);
    let saved = from_bounds(WindowBounds::Windowed(bounds), Some(RIGHT.into())).unwrap();
    let displays = [
        (Some(LEFT.into()), rect(0., 0., 1920., 1080.)),
        (Some(RIGHT.into()), rect(0., 0., 1280., 960.)),
    ];
    assert_eq!(
        restore(&saved, &displays),
        Some((WindowBounds::Windowed(bounds), 1))
    );
}

#[test]
fn removed_display_or_unreachable_coordinates_request_default_placement() {
    let displays = [(Some(RIGHT.into()), rect(0., 40., 1920., 1040.))];
    let bounds = WindowBounds::Windowed(rect(-1800., 100., 1200., 800.));
    let missing_display = from_bounds(bounds, Some(LEFT.into())).unwrap();
    assert!(restore(&missing_display, &displays).is_none());
    let missing_coordinates = from_bounds(bounds, None).unwrap();
    assert!(restore(&missing_coordinates, &displays).is_none());
    assert!(restore(&missing_coordinates, &[]).is_none());
}

#[test]
fn changed_work_area_clamps_size_and_position_without_covering_the_taskbar() {
    let saved = from_bounds(
        WindowBounds::Maximized(rect(-1800., -300., 1600., 1000.)),
        Some(LEFT.into()),
    )
    .unwrap();
    let work_area = rect(0., 40., 1024., 728.);
    assert_eq!(
        restore(&saved, &[(Some(LEFT.into()), work_area)]),
        Some((WindowBounds::Maximized(work_area), 0)),
    );
    assert_eq!(centered(work_area), Some(work_area));
}

#[test]
fn absent_display_identifier_uses_the_screen_containing_the_restore_center() {
    let bounds = rect(-1600., 100., 1200., 800.);
    let saved = from_bounds(WindowBounds::Windowed(bounds), None).unwrap();
    let displays = [
        (Some(RIGHT.into()), rect(0., 0., 1920., 1080.)),
        (Some(LEFT.into()), rect(-1920., 0., 1920., 1080.)),
    ];
    assert_eq!(
        restore(&saved, &displays),
        Some((WindowBounds::Windowed(bounds), 1))
    );
    assert!(centered(rect(0., 0., 0., 100.)).is_none());
    assert!(centered(rect(f32::NAN, 0., 100., 100.)).is_none());
}
