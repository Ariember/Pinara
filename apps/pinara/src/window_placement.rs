use gpui_kit::{App, Bounds, DisplayId, Pixels, Window, WindowBounds, point, px, size};
use pinara_engine::persistence::editor_session::WindowPlacement;

pub(crate) fn capture(window: &Window, cx: &App) -> Option<WindowPlacement> {
    if !window.is_visible() {
        return None;
    }
    from_bounds(
        window.window_bounds(),
        window
            .display(cx)
            .and_then(|display| display.uuid().ok())
            .map(|id| id.to_string()),
    )
}

fn from_bounds(bounds: WindowBounds, display_uuid: Option<String>) -> Option<WindowPlacement> {
    let (bounds, maximized) = match bounds {
        WindowBounds::Windowed(bounds) => (bounds, false),
        WindowBounds::Maximized(bounds) => (bounds, true),
        WindowBounds::Fullscreen(_) => return None,
    };
    let values = [
        bounds.origin.x,
        bounds.origin.y,
        bounds.size.width,
        bounds.size.height,
    ];
    if values.iter().any(|value| !value.as_f32().is_finite()) {
        return None;
    }
    let placement = WindowPlacement {
        position: [
            bounds.origin.x.as_f32().round() as i32,
            bounds.origin.y.as_f32().round() as i32,
        ],
        size: [
            bounds.size.width.as_f32().round() as u32,
            bounds.size.height.as_f32().round() as u32,
        ],
        maximized,
        display_uuid,
    };
    placement.is_valid().then_some(placement)
}

pub(crate) fn startup(
    saved: Option<&WindowPlacement>,
    cx: &App,
) -> (WindowBounds, Option<DisplayId>) {
    let displays = cx.displays();
    let areas = displays
        .iter()
        .map(|display| {
            (
                display.uuid().ok().map(|id| id.to_string()),
                display.visible_bounds(),
            )
        })
        .collect::<Vec<_>>();
    if let Some((bounds, index)) = saved.and_then(|saved| restore(saved, &areas)) {
        return (bounds, Some(displays[index].id()));
    }
    let display = cx.primary_display();
    let bounds = display
        .as_ref()
        .and_then(|display| centered(display.visible_bounds()))
        .unwrap_or_else(|| Bounds::centered(None, size(px(1280.), px(820.)), cx));
    let bounds = if saved.is_some_and(|saved| saved.is_valid() && saved.maximized) {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    };
    (bounds, display.map(|display| display.id()))
}

fn restore(
    saved: &WindowPlacement,
    displays: &[(Option<String>, Bounds<Pixels>)],
) -> Option<(WindowBounds, usize)> {
    if !saved.is_valid() {
        return None;
    }
    let bounds = Bounds::new(
        point(px(saved.position[0] as f32), px(saved.position[1] as f32)),
        size(px(saved.size[0] as f32), px(saved.size[1] as f32)),
    );
    let index = displays
        .iter()
        .position(|(uuid, area)| match saved.display_uuid.as_ref() {
            Some(saved_uuid) => uuid.as_ref() == Some(saved_uuid),
            None => area.contains(&bounds.center()),
        })?;
    let bounds = fit(bounds, displays[index].1)?;
    Some((
        if saved.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        },
        index,
    ))
}

fn fit(mut bounds: Bounds<Pixels>, area: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    if [
        area.origin.x,
        area.origin.y,
        area.size.width,
        area.size.height,
    ]
    .iter()
    .any(|value| !value.as_f32().is_finite())
        || area.size.width <= px(0.)
        || area.size.height <= px(0.)
    {
        return None;
    }
    bounds.size.width = bounds.size.width.min(area.size.width);
    bounds.size.height = bounds.size.height.min(area.size.height);
    bounds.origin.x = bounds
        .origin
        .x
        .clamp(area.left(), area.right() - bounds.size.width);
    bounds.origin.y = bounds
        .origin
        .y
        .clamp(area.top(), area.bottom() - bounds.size.height);
    Some(bounds)
}

fn centered(area: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    let mut bounds = fit(Bounds::new(area.origin, size(px(1280.), px(820.))), area)?;
    bounds.origin = point(
        area.origin.x + (area.size.width - bounds.size.width) / 2.,
        area.origin.y + (area.size.height - bounds.size.height) / 2.,
    );
    Some(bounds)
}

#[cfg(test)]
#[path = "app/editor_session/tests/window_placement.rs"]
mod tests;
