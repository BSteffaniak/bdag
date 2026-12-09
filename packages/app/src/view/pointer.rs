//! Pointer feedback: clickable rectangles get a hand pointer (OSC 22) where
//! the terminal supports it, registered next to their click routing so the
//! two cannot drift apart.

use bmux_tui::geometry::Rect;
use bmux_tui::hit::{HitRegion, HitRole};
use bmux_tui::paint::PaintCx;
use bmux_tui::pointer::{PointerIntent, PointerShape};

/// Mark `rect` as a button or link.
pub fn action(cx: &mut PaintCx<'_, '_>, rect: Rect) {
    if rect.width > 0 && rect.height > 0 {
        cx.push_hit(
            HitRegion::new(format!("bdag.{}.{}", rect.x, rect.y), rect).role(HitRole::Action),
        );
    }
}

/// Mark `rect` as a surface that pans when dragged: an open hand, a
/// closed one while `held`.
pub fn grab(cx: &mut PaintCx<'_, '_>, rect: Rect, held: bool) {
    if rect.width > 0 && rect.height > 0 {
        let shape = if held {
            PointerShape::Grabbing
        } else {
            PointerShape::Grab
        };
        cx.push_hit(
            HitRegion::new("bdag.grab", rect)
                .role(HitRole::DragHandle)
                .pointer_intent(PointerIntent::Shape(shape)),
        );
    }
}

/// Cover what was painted so far, so a modal's backdrop shows the default
/// pointer instead of the controls beneath it.
pub fn backdrop(cx: &mut PaintCx<'_, '_>, area: Rect) {
    cx.push_hit(HitRegion::new("bdag.backdrop", area).role(HitRole::Background));
}
