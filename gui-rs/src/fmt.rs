//! Small formatting helpers used across views.

/// Format seconds as `m:ss` (the transport footer / row meta label).
pub fn mmss(secs: f64) -> String {
    let v = secs.max(0.0).round() as i64;
    let m = v / 60;
    let s = v % 60;
    format!("{}:{:02}", m, s)
}

/// Format seconds as a human duration, used by Stats cards.
pub fn big_secs(secs: f64) -> String {
    let v = secs.max(0.0).round() as i64;
    let h = v / 3600;
    let m = (v % 3600) / 60;
    let s = v % 60;
    if h > 0 {
        return format!("{}h {}m", h, m);
    }
    if m > 0 {
        return format!("{}m {}s", m, s);
    }
    format!("{}s", s)
}

/// Five clickable stars for a song rating. Returns `Some(new_rating)` when
/// the user clicks a star (clicking the current star again clears it to 0).
pub fn stars_widget(ui: &mut egui::Ui, current: Option<i64>) -> Option<i64> {
    let cur = current.unwrap_or(0);
    let mut changed = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 1.0;
        for star in 1..=5 {
            let filled = star <= cur;
            let label = if filled { "★" } else { "☆" };
            let btn = egui::Button::new(label).frame(false);
            if ui.add(btn).on_hover_text(format!("{star} star(s)")).clicked() {
                changed = Some(if star == cur { 0 } else { star });
            }
        }
    });
    changed
}

/// Compact read-only star string for list rows: `★★★☆☆`.
pub fn star_string(rating: Option<i64>) -> String {
    let cur = rating.unwrap_or(0).clamp(0, 5) as usize;
    format!("{}{}", "★".repeat(cur), "☆".repeat(5 - cur))
}

/// HTML-escape for `egui::RichText` doesn't need it but for raw markup
/// we still want a helper to centralise the rules.
#[allow(dead_code)]
pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}
