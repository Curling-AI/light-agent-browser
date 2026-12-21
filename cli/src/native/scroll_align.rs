//! Fork: keeps the alignment the click-point scroll asks for on engines that
//! ignore the `block` option of `scrollIntoView`.
//!
//! Before a click, `element.rs` (`CLICK_POINT_BODY`) scrolls the target with
//! `scrollIntoView({ block: 'nearest' })` when its center is already in the
//! viewport, and with `{ block: 'center' }` when it is not. Lightpanda ignores
//! `block` and aligns the element's top edge with the top of the viewport for
//! every value. A target below a fixed or sticky header then ends up under the
//! header, even one that was fully visible before the scroll, and the hit test
//! refuses the click as covered although the page could show the target.
//!
//! [`KEEP_BLOCK_ALIGNMENT_JS`] defines `keepBlockAlignment`, which wraps that
//! scroll. When the scroll matches what an engine that ignored `block` does, it
//! moves the window to where the requested alignment would have put the
//! element: back where it was for `nearest` on an element that was already
//! fully visible (or the smallest scroll that shows one cut off at an edge),
//! and to the vertical center of the viewport for `center`. The scroll matches
//! when all of these hold:
//!
//! - the element's window scrolled,
//! - the element moved by exactly that amount, so no scroll container inside
//!   the window moved it (Lightpanda does not scroll inner containers), and
//! - the window landed where aligning the element's top with the viewport's top
//!   puts it, within the window's scroll range.
//!
//! A browser that honors `block` (Chrome) only lands there when the requested
//! alignment does too, or when both are clamped at the same end of the scroll
//! range, so the correction is zero or a no-op scroll there and Chrome's
//! behavior does not change. Only the block (vertical) axis is corrected:
//! Lightpanda does not scroll horizontally in `scrollIntoView`.
//!
//! Real overlays still refuse the click. The correction only moves the window,
//! and the hit test that names a covering element runs after it, so a modal or
//! banner over the element's new position is still reported as covering it.

/// JavaScript that defines `keepBlockAlignment(target, block, scroll)`.
/// `scroll` is called once and must scroll `target` into view with `block`;
/// the window of `target` is then corrected as described in the module docs.
/// The snippet uses the `get` and `call` accessors of `DOM_ACCESS_JS`, so it is
/// placed after them.
pub(crate) const KEEP_BLOCK_ALIGNMENT_JS: &str = r#"
    const keepBlockAlignment = (target, block, scroll) => {
        const doc = get(target, 'ownerDocument');
        const win = get(doc, 'defaultView');
        const box = () => call(target, 'getBoundingClientRect');
        const before = box();
        const startY = win ? win.scrollY : NaN;
        scroll();
        if (!win || !before || !Number.isFinite(startY) || typeof win.scrollBy !== 'function') return;
        const after = box();
        const vh = win.innerHeight;
        const moved = win.scrollY - startY;
        if (!after || !(vh > 0) || !(Math.abs(moved) >= 1)) return;
        // Only the window moved the element: no scroll container inside it did.
        if (Math.abs(before.top - after.top - moved) > 1) return;
        // The window landed where aligning the element's top with the viewport's puts it.
        const scroller = get(doc, 'scrollingElement') || get(doc, 'documentElement');
        const height = scroller ? get(scroller, 'scrollHeight') : NaN;
        const maxY = Number.isFinite(height) ? Math.max(0, height - vh) : Infinity;
        const topAligned = Math.min(Math.max(startY + before.top, 0), maxY);
        if (Math.abs(win.scrollY - topAligned) > 1) return;
        // Where `block` puts the element's top edge in the viewport.
        const h = after.height;
        let wanted;
        if (block === 'center') {
            wanted = (vh - h) / 2;
        } else if (block === 'nearest') {
            if ((before.top >= 0 && before.bottom <= vh) || (before.top < 0 && before.bottom > vh)) wanted = before.top;
            else if ((before.top < 0) === (h <= vh)) wanted = 0;
            else wanted = vh - h;
        } else {
            return;
        }
        const fix = after.top - wanted;
        if (!(Math.abs(fix) > 1)) return;
        try {
            win.scrollBy({ top: fix, left: 0, behavior: 'instant' });
        } catch (e) {
            win.scrollBy(0, fix);
        }
    };
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// A page model in plain JavaScript: one window with a document of
    /// `docHeight`, an element at document offset `elTop` with height `elHeight`,
    /// and a `scrollIntoView` that either honors `block` (a spec-compliant
    /// engine) or always aligns the top edge (an engine that ignores `block`).
    /// `extra` moves the element by a further amount during the scroll, as a
    /// scroll container inside the window would. `fixed` keeps the element in
    /// place when the window scrolls, and `inert` makes `scrollIntoView` do
    /// nothing, like an engine without scrolling. `padding` is a
    /// `scroll-padding-top` that a browser honoring `block` respects.
    const HARNESS: &str = r#"
const get = (o, p) => (o == null ? undefined : o[p]);
const call = (o, p, ...args) => (o == null || typeof o[p] !== 'function' ? undefined : o[p](...args));
__KEEP_BLOCK_ALIGNMENT_JS__
const page = ({ vh = 1000, docHeight = 5000, elTop, elHeight = 40, startY = 0, honorsBlock, extra = 0, fixed = false, inert = false, padding = 0 }) => {
    const maxY = Math.max(0, docHeight - vh);
    const clamp = (y) => Math.min(Math.max(y, 0), maxY);
    let shift = 0;
    const win = {
        innerHeight: vh,
        scrollY: clamp(startY),
        scrollBy(a, b) {
            const dy = typeof a === 'object' ? a.top : b;
            this.scrollY = clamp(this.scrollY + dy);
        },
    };
    const top = () => elTop - shift - (fixed ? 0 : win.scrollY);
    const el = {
        getBoundingClientRect() {
            const t = top();
            return { top: t, bottom: t + elHeight, height: elHeight };
        },
        scrollIntoView(opts) {
            if (inert) return;
            shift += extra;
            const t = top();
            let dy;
            if (!honorsBlock) dy = t;
            else if (opts.block === 'center') dy = t + elHeight / 2 - (padding + (vh - padding) / 2);
            else if (t >= padding && t + elHeight <= vh) dy = 0;
            else if (t < padding) dy = t - padding;
            else dy = t + elHeight - vh;
            win.scrollY = clamp(win.scrollY + dy);
        },
    };
    const doc = { defaultView: win, scrollingElement: { scrollHeight: docHeight } };
    el.ownerDocument = doc;
    return { el, win };
};
const run = (opts, block) => {
    const { el, win } = page(opts);
    keepBlockAlignment(el, block, () => el.scrollIntoView({ block: block }));
    return { top: el.getBoundingClientRect().top, scrollY: win.scrollY };
};
const results = {
    // An engine that ignores `block`.
    ignoredNearestVisible: run({ elTop: 130, honorsBlock: false }, 'nearest'),
    ignoredNearestCutBelow: run({ elTop: 980, honorsBlock: false }, 'nearest'),
    ignoredCenterBelowFold: run({ elTop: 2690, honorsBlock: false }, 'center'),
    ignoredCenterNearEnd: run({ elTop: 4500, honorsBlock: false }, 'center'),
    ignoredNearestNearEnd: run({ elTop: 4400, startY: 3800, honorsBlock: false }, 'nearest'),
    ignoredInnerScroller: run({ elTop: 2690, honorsBlock: false, extra: 300 }, 'center'),
    ignoredFixed: run({ elTop: 130, honorsBlock: false, fixed: true }, 'nearest'),
    inertCenter: run({ elTop: 2690, honorsBlock: false, inert: true }, 'center'),
    // A browser that honors `block`.
    honoredNearestVisible: run({ elTop: 130, honorsBlock: true }, 'nearest'),
    honoredNearestCutAbove: run({ elTop: 990, startY: 1000, honorsBlock: true }, 'nearest'),
    honoredNearestCutBelow: run({ elTop: 980, honorsBlock: true }, 'nearest'),
    honoredCenterBelowFold: run({ elTop: 2690, honorsBlock: true }, 'center'),
    honoredCenterAtTop: run({ elTop: 0, startY: 3000, honorsBlock: true }, 'center'),
    honoredCenterNearEnd: run({ elTop: 4950, honorsBlock: true }, 'center'),
    honoredCenterScrollPadding: run({ elTop: 2690, honorsBlock: true, padding: 120 }, 'center'),
};
console.log(JSON.stringify(results));
"#;

    fn run_harness() -> Option<Value> {
        let node_available = std::process::Command::new("node")
            .arg("--version")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false);
        if !node_available {
            return None;
        }
        let script = HARNESS.replace("__KEEP_BLOCK_ALIGNMENT_JS__", KEEP_BLOCK_ALIGNMENT_JS);
        let output = std::process::Command::new("node")
            .arg("-e")
            .arg(&script)
            .output()
            .expect("node runs the alignment harness");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Some(serde_json::from_slice(&output.stdout).expect("harness prints JSON"))
    }

    fn top(results: &Value, case: &str) -> f64 {
        results[case]["top"].as_f64().unwrap()
    }

    fn scroll_y(results: &Value, case: &str) -> f64 {
        results[case]["scrollY"].as_f64().unwrap()
    }

    #[test]
    fn an_ignored_block_is_corrected_in_the_window() {
        let Some(results) = run_harness() else {
            return;
        };
        // `nearest` on a visible element leaves it where it was.
        assert_eq!(top(&results, "ignoredNearestVisible"), 130.0);
        assert_eq!(scroll_y(&results, "ignoredNearestVisible"), 0.0);
        // `nearest` on an element cut off at the bottom aligns its bottom edge.
        assert_eq!(top(&results, "ignoredNearestCutBelow"), 960.0);
        // `center` puts the element in the middle of the viewport.
        assert_eq!(top(&results, "ignoredCenterBelowFold"), 480.0);
        // Clamped at the end of the scroll range, the element stays below the
        // middle, where the window cannot follow.
        assert_eq!(scroll_y(&results, "ignoredCenterNearEnd"), 4000.0);
        assert_eq!(top(&results, "ignoredCenterNearEnd"), 500.0);
        // A clamped `nearest` on a visible element is undone too.
        assert_eq!(scroll_y(&results, "ignoredNearestNearEnd"), 3800.0);
        assert_eq!(top(&results, "ignoredNearestNearEnd"), 600.0);
    }

    #[test]
    fn other_movements_are_left_alone() {
        let Some(results) = run_harness() else {
            return;
        };
        // A scroll container inside the window also moved the element.
        assert_eq!(top(&results, "ignoredInnerScroller"), 0.0);
        // The window scrolled, but a fixed element did not move with it.
        assert_eq!(scroll_y(&results, "ignoredFixed"), 130.0);
        assert_eq!(top(&results, "ignoredFixed"), 130.0);
        // Nothing scrolled, so nothing is corrected.
        assert_eq!(scroll_y(&results, "inertCenter"), 0.0);
        assert_eq!(top(&results, "inertCenter"), 2690.0);
    }

    #[test]
    fn a_browser_that_honors_block_keeps_its_scroll() {
        let Some(results) = run_harness() else {
            return;
        };
        for (case, expected_top, expected_y) in [
            ("honoredNearestVisible", 130.0, 0.0),
            ("honoredNearestCutAbove", 0.0, 990.0),
            ("honoredNearestCutBelow", 960.0, 20.0),
            ("honoredCenterBelowFold", 480.0, 2210.0),
            ("honoredCenterAtTop", 0.0, 0.0),
            ("honoredCenterNearEnd", 950.0, 4000.0),
            ("honoredCenterScrollPadding", 540.0, 2150.0),
        ] {
            assert_eq!(top(&results, case), expected_top, "{case}: {results}");
            assert_eq!(scroll_y(&results, case), expected_y, "{case}: {results}");
        }
    }
}
