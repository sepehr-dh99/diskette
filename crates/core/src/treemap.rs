//! Squarified treemap layout (Bruls, Huizing, van Wijk 2000).

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Rect { x, y, w, h }
    }
    pub fn area(&self) -> f64 {
        self.w * self.h
    }
}

/// Lays out `values` (largest first, all > 0) inside `bounds`. Returns one
/// rectangle per value, in the same order, whose areas are proportional to the
/// values and whose aspect ratios stay close to 1.
pub fn squarify(values: &[f64], bounds: Rect) -> Vec<Rect> {
    let n = values.len();
    let mut out = vec![Rect::default(); n];
    let total: f64 = values.iter().filter(|v| **v > 0.0).sum();
    if n == 0 || total <= 0.0 || bounds.area() <= 0.0 {
        return out;
    }
    let scale = bounds.area() / total;
    let areas: Vec<f64> = values.iter().map(|v| v.max(0.0) * scale).collect();
    let mut free = bounds;
    let mut i = 0;
    while i < n {
        let short = free.w.min(free.h);
        if short <= 0.0 {
            break;
        }
        let mut end = i + 1;
        let mut best = worst(&areas[i..end], short);
        while end < n {
            let next = worst(&areas[i..end + 1], short);
            if next > best {
                break;
            }
            best = next;
            end += 1;
        }
        let row_sum: f64 = areas[i..end].iter().sum();
        if free.w >= free.h {
            let col_w = if free.h > 0.0 { row_sum / free.h } else { 0.0 };
            let mut y = free.y;
            for k in i..end {
                let h = if col_w > 0.0 { areas[k] / col_w } else { 0.0 };
                out[k] = Rect::new(free.x, y, col_w, h);
                y += h;
            }
            free.x += col_w;
            free.w -= col_w;
        } else {
            let row_h = if free.w > 0.0 { row_sum / free.w } else { 0.0 };
            let mut x = free.x;
            for k in i..end {
                let w = if row_h > 0.0 { areas[k] / row_h } else { 0.0 };
                out[k] = Rect::new(x, free.y, w, row_h);
                x += w;
            }
            free.y += row_h;
            free.h -= row_h;
        }
        i = end;
    }
    out
}

fn worst(row: &[f64], short: f64) -> f64 {
    let s: f64 = row.iter().sum();
    if s <= 0.0 {
        return f64::INFINITY;
    }
    let (min, max) = row.iter().fold((f64::INFINITY, 0.0f64), |(lo, hi), v| {
        (lo.min(*v), hi.max(*v))
    });
    let s2 = s * s;
    let w2 = short * short;
    (w2 * max / s2).max(s2 / (w2 * min.max(f64::MIN_POSITIVE)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn areas_are_proportional_and_inside() {
        let vals = [600.0, 300.0, 50.0, 30.0, 20.0];
        let b = Rect::new(0.0, 0.0, 1.5, 1.0);
        let rects = squarify(&vals, b);
        let total: f64 = vals.iter().sum();
        for (v, r) in vals.iter().zip(&rects) {
            let expect = v / total * b.area();
            assert!((r.area() - expect).abs() < 1e-9, "{r:?}");
            assert!(r.x >= -1e-9 && r.y >= -1e-9);
            assert!(r.x + r.w <= b.w + 1e-9 && r.y + r.h <= b.h + 1e-9);
        }
    }

    #[test]
    fn handles_empty_and_zero() {
        assert!(squarify(&[], Rect::new(0.0, 0.0, 1.0, 1.0)).is_empty());
        let r = squarify(&[0.0, 0.0], Rect::new(0.0, 0.0, 1.0, 1.0));
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn many_equal_items_are_squarish() {
        let vals = vec![1.0; 16];
        let rects = squarify(&vals, Rect::new(0.0, 0.0, 1.0, 1.0));
        for r in rects {
            let ratio = (r.w / r.h).max(r.h / r.w);
            assert!(ratio < 2.1, "{r:?}");
        }
    }
}
