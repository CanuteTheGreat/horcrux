//! Charts drawn from real series: line / area, stacked area, spark. SVG for the shapes (stretched to the box, strokes
//! stay 2 px), HTML for every label, so text never stretches, clips or runs over a card edge, at any width.
//! A gap (NaN) breaks the line; nothing is interpolated or invented. Hover shows a crosshair and a tooltip.

use super::super::{clock, fmt};
use leptos::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Unit {
    Percent,
    /// GiB values (the series holds MiB)
    GibFromMib,
    Bytes,
    Rate,
    Raw,
}

impl Unit {
    pub fn fmt(self, v: f64) -> String {
        match self {
            Unit::Percent => format!("{:.0} %", v),
            Unit::GibFromMib => format!("{:.1} GiB", v / 1024.0),
            Unit::Bytes => fmt::bytes(v.max(0.0) as u64),
            Unit::Rate => fmt::rate(v),
            Unit::Raw => format!("{v:.1}"),
        }
    }
    fn tick(self, v: f64) -> String {
        match self {
            Unit::Percent => format!("{:.0}%", v),
            Unit::GibFromMib => format!("{:.0}", v / 1024.0),
            u => u.fmt(v),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    pub name: String,
    pub color: &'static str,
    pub points: Vec<f64>,
}

/// Round a maximum up to a tidy axis end (1, 2, 5 x 10^n).
pub fn nice_max(v: f64) -> f64 {
    if v <= 0.0 || !v.is_finite() {
        return 1.0;
    }
    let p = 10f64.powf(v.log10().floor());
    let m = v / p;
    let n = if m <= 1.0 {
        1.0
    } else if m <= 2.0 {
        2.0
    } else if m <= 5.0 {
        5.0
    } else {
        10.0
    };
    n * p
}

/// Path data in a 1000 x 100 box (y grows downward). Returns (line, area). NaN breaks the line.
pub fn paths(points: &[f64], base: &[f64], max: f64) -> (String, String) {
    let n = points.len();
    if n < 2 || max <= 0.0 {
        return (String::new(), String::new());
    }
    let x = |i: usize| 1000.0 * i as f64 / (n - 1) as f64;
    let y = |v: f64| 100.0 - 100.0 * (v / max).clamp(0.0, 1.0);
    let mut line = String::new();
    let mut area = String::new();
    let mut i = 0;
    while i < n {
        if points[i].is_nan() {
            i += 1;
            continue;
        }
        let start = i;
        let mut seg = String::new();
        while i < n && !points[i].is_nan() {
            seg.push_str(&format!(
                "{}{:.1} {:.1}",
                if i == start { "M" } else { "L" },
                x(i),
                y(points[i])
            ));
            i += 1;
        }
        let end = i - 1;
        line.push_str(&seg);
        area.push_str(&seg);
        for j in (start..=end).rev() {
            area.push_str(&format!("L{:.1} {:.1}", x(j), y(base[j])));
        }
        area.push('Z');
    }
    (line, area)
}

/// Cumulative tops for stacked layers: layer k's points are the sum of layers 0..=k.
pub fn stack(series: &[Series]) -> Vec<Vec<f64>> {
    let n = series.first().map_or(0, |s| s.points.len());
    let mut acc = vec![0.0; n];
    series
        .iter()
        .map(|s| {
            for (i, a) in acc.iter_mut().enumerate() {
                *a += s
                    .points
                    .get(i)
                    .copied()
                    .filter(|v| !v.is_nan())
                    .unwrap_or(0.0);
            }
            acc.clone()
        })
        .collect()
}

fn x_labels(times: &[i64], count: usize) -> Vec<String> {
    if times.len() < 2 || count < 2 {
        return vec![];
    }
    let span = times[times.len() - 1] - times[0];
    (0..count)
        .map(|k| {
            let i = ((times.len() - 1) * k) / (count - 1);
            if span > 36 * 3600 {
                clock::day(times[i])
            } else {
                clock::time(times[i])
            }
        })
        .collect()
}

#[component]
pub fn Chart(
    #[prop(into)] series: Signal<Vec<Series>>,
    #[prop(into)] times: Signal<Vec<i64>>,
    unit: Unit,
    /// Fixed axis maximum (100 for percent, total RAM for memory); `None` = fit the data.
    #[prop(optional, into)]
    max: MaybeSignal<Option<f64>>,
    #[prop(optional)] stacked: bool,
    #[prop(optional)] height: Option<u32>,
    /// Grow to the height the card gives it (the card is a flex column); `height` is then only the minimum.
    #[prop(optional)]
    fill: bool,
    #[prop(into)] label: String,
    /// Shown instead of the plot when there is nothing stored yet.
    #[prop(optional, into)]
    empty: Option<String>,
    #[prop(optional)] xticks: Option<usize>,
) -> impl IntoView {
    let height = height.unwrap_or(150);
    let hover = create_rw_signal(None::<(usize, f64, f64)>);
    let layers = create_memo(move |_| {
        let s = series.get();
        if stacked {
            stack(&s)
        } else {
            s.iter().map(|x| x.points.clone()).collect()
        }
    });
    let ymax = create_memo(move |_| {
        if let Some(m) = max.get() {
            return m;
        }
        let top = layers
            .get()
            .iter()
            .flatten()
            .copied()
            .filter(|v| !v.is_nan())
            .fold(0.0f64, f64::max);
        nice_max(top)
    });
    let has_data = move || {
        layers.get().iter().any(|l| l.iter().any(|v| !v.is_nan())) && times.get().len() >= 2
    };
    let aria = label.clone();
    let empty_text = empty.unwrap_or_else(|| "Nothing stored for this range yet.".to_string());
    view! {
        <div class="chartbox" class:fill=fill style=if fill { format!("min-height:{}px", height.min(110)) } else { format!("height:{height}px") } role="img" aria-label=aria>
            {move || if !has_data() {
                view! { <div class="chart-empty">{empty_text.clone()}</div> }.into_view()
            } else {
                let m = ymax.get();
                let ticks = [m, m / 2.0, 0.0];
                let xl = x_labels(&times.get(), xticks.unwrap_or(5));
                view! {
                    <div class="chart-y">{ticks.iter().map(|t| view! { <span>{unit.tick(*t)}</span> }).collect_view()}</div>
                    <div class="chart-plot"
                        on:mousemove=move |e| {
                            let el = event_target::<web_sys::Element>(&e);
                            let el = el.closest(".chart-plot").ok().flatten().unwrap_or(el);
                            let r = el.get_bounding_client_rect();
                            let n = times.get_untracked().len();
                            if r.width() > 0.0 && n > 1 {
                                let f = ((e.client_x() as f64 - r.left()) / r.width()).clamp(0.0, 1.0);
                                hover.set(Some((((n - 1) as f64 * f).round() as usize, e.client_x() as f64, e.client_y() as f64)));
                            }
                        }
                        on:mouseleave=move |_| hover.set(None)>
                        <svg viewBox="0 0 1000 100" preserveAspectRatio="none" aria-hidden="true">
                            <line x1="0" x2="1000" y1="0" y2="0" class="g"/><line x1="0" x2="1000" y1="50" y2="50" class="g"/><line x1="0" x2="1000" y1="100" y2="100" class="g"/>
                            {move || {
                                let ls = layers.get();
                                let ss = series.get();
                                let m = ymax.get();
                                let zero = vec![0.0; ls.first().map_or(0, |l| l.len())];
                                ss.iter().enumerate().rev().map(|(k, s)| {
                                    let base = if stacked && k > 0 { &ls[k - 1] } else { &zero };
                                    let (line, area) = paths(&ls[k], base, m);
                                    view! {
                                        <path d=area fill=s.color opacity=if stacked { ".85" } else { ".16" }/>
                                        {(!stacked).then(|| view! { <path d=line fill="none" stroke=s.color stroke-width="2" vector-effect="non-scaling-stroke" stroke-linejoin="round"/> })}
                                    }
                                }).collect_view()
                            }}
                        </svg>
                        {move || hover.get().map(|(i, _, _)| {
                            let n = times.get().len().max(2);
                            view! { <i class="chart-cross" style=format!("left:{:.2}%", 100.0 * i as f64 / (n - 1) as f64)></i> }
                        })}
                    </div>
                    <div class="chart-x">{xl.into_iter().map(|t| view! { <span>{t}</span> }).collect_view()}</div>
                }.into_view()
            }}
            {move || hover.get().and_then(|(i, cx, cy)| {
                let ts = times.get();
                let ss = series.get();
                let t = *ts.get(i)?;
                let rows: Vec<_> = ss.iter().filter_map(|s| s.points.get(i).copied().filter(|v| !v.is_nan()).map(|v| (s.name.clone(), s.color, v))).collect();
                if rows.is_empty() {
                    return None;
                }
                let total: f64 = rows.iter().map(|r| r.2).sum();
                let vw = web_sys::window().and_then(|w| w.inner_width().ok()).and_then(|v| v.as_f64()).unwrap_or(1200.0);
                let left = if cx > vw - 220.0 { cx - 200.0 } else { cx + 14.0 };
                Some(view! {
                    <div class="tip" style=format!("left:{left}px;top:{}px", cy + 14.0)>
                        <div class="faint">{clock::date_time(t)}</div>
                        {rows.iter().map(|(n, c, v)| view! {
                            <div class="row" style="gap:6px"><i class="sw" style=format!("background:{c}")></i><span>{n.clone()}</span><span class="grow"></span><b>{unit.fmt(*v)}</b></div>
                        }).collect_view()}
                        {(stacked && rows.len() > 1).then(|| view! { <div class="row" style="gap:6px;border-top:1px solid var(--line);margin-top:3px;padding-top:3px"><span>"Total"</span><span class="grow"></span><b>{unit.fmt(total)}</b></div> })}
                    </div>
                })
            })}
        </div>
    }
}

/// Tiny trend line for a table cell or a tile.
#[component]
pub fn Spark(
    #[prop(into)] points: Signal<Vec<f64>>,
    #[prop(optional)] color: Option<&'static str>,
    #[prop(optional)] max: Option<f64>,
) -> impl IntoView {
    let color = color.unwrap_or("var(--s1)");
    view! {
        <svg class="sparkw" width="80" height="22" viewBox="0 0 1000 100" preserveAspectRatio="none" aria-hidden="true">
            {move || {
                let p = points.get();
                let m = max.unwrap_or_else(|| nice_max(p.iter().copied().filter(|v| !v.is_nan()).fold(0.0, f64::max)));
                let (line, _) = paths(&p, &vec![0.0; p.len()], m);
                view! { <path d=line fill="none" stroke=color stroke-width="1.6" vector-effect="non-scaling-stroke" stroke-linejoin="round"/> }
            }}
        </svg>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axis_ends_are_tidy() {
        assert_eq!(nice_max(0.0), 1.0);
        assert_eq!(nice_max(0.7), 1.0);
        assert_eq!(nice_max(1.4), 2.0);
        assert_eq!(nice_max(37.0), 50.0);
        assert_eq!(nice_max(61.0), 100.0);
        assert_eq!(nice_max(4_300_000.0), 5_000_000.0);
    }

    #[test]
    fn gaps_break_the_line_and_nothing_is_drawn_for_them() {
        let (line, area) = paths(&[10.0, 20.0, f64::NAN, 30.0, 40.0], &[0.0; 5], 100.0);
        assert_eq!(line.matches('M').count(), 2, "{line}");
        assert_eq!(area.matches('Z').count(), 2);
        assert!(line.starts_with("M0.0 90.0"), "{line}");
        assert!(line.ends_with("L1000.0 60.0"), "{line}");
        assert_eq!(paths(&[1.0], &[0.0], 10.0), (String::new(), String::new()));
    }

    #[test]
    fn stacking_accumulates() {
        let mk = |v: &[f64]| Series {
            name: "x".into(),
            color: "red",
            points: v.to_vec(),
        };
        let st = stack(&[mk(&[1.0, 2.0]), mk(&[3.0, f64::NAN]), mk(&[1.0, 1.0])]);
        assert_eq!(st[0], vec![1.0, 2.0]);
        assert_eq!(st[1], vec![4.0, 2.0]);
        assert_eq!(st[2], vec![5.0, 3.0]);
    }

    #[test]
    fn units_read_plainly() {
        assert_eq!(Unit::Percent.fmt(17.6), "18 %");
        assert_eq!(Unit::GibFromMib.fmt(12_493.0), "12.2 GiB");
        assert_eq!(Unit::Rate.fmt(2_097_152.0), "2.0 MiB/s");
    }
}
