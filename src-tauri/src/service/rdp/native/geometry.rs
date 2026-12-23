#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

pub(crate) fn physical(css: [f64; 4], scale: f64, bounds: [i32; 4]) -> Option<Rect> {
    let [cx, cy, cw, ch] = css;
    let [left, top, right, bottom] = bounds;
    if !scale.is_finite()
        || scale <= 0.0
        || cx < 0.0
        || cy < 0.0
        || cw < 1.0
        || ch < 1.0
        || left < 0
        || top < 0
        || right <= left
        || bottom <= top
    {
        return None;
    }
    // Round edges once so two adjacent panes share the same device pixel edge.
    let edge = |css: f64, start: i32, end: i32| {
        let px = (css * scale).round();
        (px >= 0.0 && px <= f64::from(end - start)).then(|| start + px as i32)
    };
    let x = edge(cx, left, right)?;
    let y = edge(cy, top, bottom)?;
    let width = edge(cx + cw, left, right)?.checked_sub(x)?;
    let height = edge(cy + ch, top, bottom)?.checked_sub(y)?;
    if width <= 0 || height <= 0 || width > 8192 || height > 8192 || width * height > 16_777_216 {
        return None;
    }
    Some(Rect {
        x,
        y,
        width: width as u32,
        height: height as u32,
    })
}

#[cfg(any(windows, test))]
pub(crate) fn right_clip(rect: Rect, css: [f64; 4], scale: f64, bounds: [i32; 4]) -> Option<u32> {
    let [x, y, w, h] = css;
    physical(css, scale, bounds)?;
    // Outward rounding guarantees that no fractional panel pixel is covered.
    let left = (x * scale).floor() as i64 + i64::from(bounds[0]);
    let right = ((x + w) * scale).ceil() as i64 + i64::from(bounds[0]);
    let top = (y * scale).floor() as i64 + i64::from(bounds[1]);
    let bottom = ((y + h) * scale).ceil() as i64 + i64::from(bounds[1]);
    let width = u32::try_from(left - i64::from(rect.x)).ok()?;
    (width > 0
        && width < rect.width
        && right >= i64::from(rect.x) + i64::from(rect.width)
        && top <= i64::from(rect.y)
        && bottom >= i64::from(rect.y) + i64::from(rect.height))
    .then_some(width)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_rounds_out_and_requires_a_right_edge() {
        let bounds = [10, 20, 1510, 1020];
        let r = physical([0., 0., 1000., 600.], 1.25, bounds).unwrap();
        assert_eq!(
            right_clip(r, [700.5, 0., 300., 600.], 1.25, bounds),
            Some(875)
        );
        for bad in [
            [600., 0., 300., 600.],
            [700., 1., 300., 599.],
            [f64::NAN, 0., 1., 1.],
        ] {
            assert_eq!(right_clip(r, bad, 1.25, bounds), None);
        }
    }

    #[test]
    fn dpi_zoom_and_webview_offset() {
        let scale = 1.25 * 1.2;
        let bounds = [80, 31, 1600, 1000];
        let first = physical([2.0, 4.0, 350.5, 200.0], scale, bounds).unwrap();
        assert_eq!(
            first,
            Rect {
                x: 83,
                y: 37,
                width: 526,
                height: 300
            }
        );
        let second = physical([352.5, 4.0, 100.0, 200.0], scale, bounds).unwrap();
        assert_eq!(first.x + first.width as i32, second.x);
    }

    #[test]
    fn reject_clipping_empty_overflow_and_nonfinite() {
        for css in [
            [0., 0., 0., 128.],
            [-1., 0., 20., 20.],
            [1., 1., 800., 600.],
            [0., f64::NAN, 1., 1.],
            [0., 0., f64::INFINITY, 2.],
        ] {
            assert!(physical(css, 1., [0, 0, 800, 600]).is_none());
        }
        let css = [0., 0., 800., 600.];
        assert!(physical(css, f64::NAN, [0, 0, 800, 600]).is_none());
        assert!(physical(css, 1., [0, 0, 0, 0]).is_none());
        assert!(physical(css, 10., [0, 0, 8000, 6000]).is_none());
        assert!(physical(css, 1., [0, 0, 800, 600]).is_some());
    }
}
