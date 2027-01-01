//! Shared pieces of the backup pages: the section tabs, the side drawer for forms, and the pure helpers (cron in words,
//! which guests no job covers, the next free id for a restore). The pure ones have unit tests.

use super::super::super::components::{Banner, Tabs};
use super::super::super::icons::Icon;
use crate::api::backup as bk;
use leptos::*;

/// (path, label) of the five sections, in the order a person meets them.
pub const SECTIONS: [(&str, &str); 6] = [
    ("/backup", "Backups"),
    ("/backup/jobs", "Jobs"),
    ("/backup/retention", "Retention"),
    ("/backup/verify", "Verify"),
    ("/backup/offsite", "Offsite"),
    ("/backup/snapshots", "Snapshots"),
];

#[component]
pub fn BackupTabs(active: &'static str) -> impl IntoView {
    let tabs = SECTIONS
        .iter()
        .map(|(p, l)| (p.to_string(), l.to_string(), None))
        .collect();
    view! { <div data-testid="backup-tabs"><Tabs tabs=tabs active=active.to_string()/></div> }
}

/// A form in a drawer from the right (a dialog full-width on a phone). Closes on Esc and on a click beside it.
#[component]
pub fn Drawer(
    open: RwSignal<bool>,
    #[prop(into)] title: MaybeSignal<String>,
    #[prop(optional, into)] testid: String,
    children: ChildrenFn,
) -> impl IntoView {
    let title: Signal<String> = Signal::derive(move || title.get());
    let _h = window_event_listener(ev::keydown, move |e| {
        if open.get_untracked() && e.key() == "Escape" {
            e.stop_propagation();
            open.set(false);
        }
    });
    let testid = if testid.is_empty() {
        "drawer".to_string()
    } else {
        testid
    };
    view! {
        {move || open.get().then(|| view! {
            <div class="scrim" style="justify-content:flex-end;padding-top:0"
                on:click=move |e| { if event_target::<web_sys::Element>(&e).class_list().contains("scrim") { open.set(false) } }>
                <aside class="drawer" role="dialog" aria-modal="true" aria-label=move || title.get() data-testid=testid.clone()>
                    <div class="dh">
                        <h2>{move || title.get()}</h2>
                        <span class="grow"></span>
                        <button class="btn icon ghost" type="button" aria-label="Close" on:click=move |_| open.set(false)>
                            <Icon name="x" class="sm"/>
                        </button>
                    </div>
                    <div style="padding:16px;overflow:auto;flex:1;min-height:0">{children()}</div>
                </aside>
            </div>
        })}
    }
}

/// Row buttons that stay on screen (the table kit shows `.rowact` only on hover; the main action must not hide).
pub fn visible(inner: View) -> View {
    view! { <span style="display:inline-flex;gap:4px;align-items:center;visibility:visible">{inner}</span> }.into_view()
}

/// A children closure for props typed `ChildrenFn` (`empty`, `right`, `actions`).
pub fn cf<V: IntoView + 'static>(f: impl Fn() -> V + 'static) -> ChildrenFn {
    std::rc::Rc::new(move || Fragment::new(vec![f().into_view()]))
}

/// What the server said, as a banner with what to do: used by every page when a list does not load.
#[component]
pub fn LoadError(#[prop(into)] what: String, #[prop(into)] detail: String) -> impl IntoView {
    view! {
        <Banner kind="crit">
            <b>{what}</b>
            <div class="muted">{detail}</div>
            <div class="muted">"Check that the node is reachable and that your account may use backups, then reload this page."</div>
        </Banner>
    }
}

/// Weekday word for a cron weekday field (0 or 7 = Sunday).
fn weekday(n: &str) -> Option<&'static str> {
    Some(match n {
        "0" | "7" => "Sunday",
        "1" => "Monday",
        "2" => "Tuesday",
        "3" => "Wednesday",
        "4" => "Thursday",
        "5" => "Friday",
        "6" => "Saturday",
        _ => return None,
    })
}

/// Cron (or the words the server also accepts) in plain words. `hm` formats an hour and a minute the way the
/// browser shows a clock. Anything not simple comes back as the expression itself, never a wrong sentence.
pub fn cron_words(cron: &str, hm: &dyn Fn(u32, u32) -> String) -> String {
    let c = cron.trim();
    match c {
        "hourly" => return "Every hour".into(),
        "daily" => return "Every day".into(),
        "weekly" => return "Every week".into(),
        "monthly" => return "Every month".into(),
        _ => {}
    }
    let f: Vec<&str> = c.split_whitespace().collect();
    if f.len() != 5 {
        return c.to_string();
    }
    let (m, h, dom, mon, dow) = (f[0], f[1], f[2], f[3], f[4]);
    let num = |s: &str| s.parse::<u32>().ok();
    if mon != "*" {
        return c.to_string();
    }
    if let (Some(h), Some(m)) = (num(h), num(m)) {
        let at = hm(h, m);
        return match (dom, dow) {
            ("*", "*") => format!("Every day at {at}"),
            ("*", d) => match weekday(d) {
                Some(w) => format!("Every {w} at {at}"),
                None => c.to_string(),
            },
            (d, "*") => match num(d) {
                Some(1) => format!("On the 1st of every month at {at}"),
                Some(n) => format!("On day {n} of every month at {at}"),
                None => c.to_string(),
            },
            _ => c.to_string(),
        };
    }
    if dom == "*" && dow == "*" {
        if let (Some(n), true) = (h.strip_prefix("*/").and_then(num), m == "0") {
            return format!("Every {n} hours");
        }
        if h == "*" {
            if let Some(n) = m.strip_prefix("*/").and_then(num) {
                return format!("Every {n} minutes");
            }
        }
    }
    c.to_string()
}

/// The browser's own way of writing a wall-clock time (12 or 24 hour), from an hour and a minute.
pub fn hm_browser(h: u32, m: u32) -> String {
    let d = js_sys::Date::new_with_year_month_day_hr_min_sec(2026, 0, 1, h as i32, m as i32, 0);
    super::super::super::clock::time((d.get_time() / 1000.0) as i64)
}

pub fn schedule_words(cron: &str) -> String {
    cron_words(cron, &hm_browser)
}

/// The schedules offered as presets: (cron, label with the time left to the browser clock style).
pub const PRESETS: [(&str, &str); 5] = [
    ("0 2 * * *", "Every night"),
    ("0 */6 * * *", "Every 6 hours"),
    ("0 3 * * 0", "Every Sunday"),
    ("0 4 1 * *", "Monthly, on the 1st"),
    ("*/15 * * * *", "Every 15 minutes"),
];

/// Does `job` (enabled or not) take `guest` into its run?
pub fn job_covers(job: &bk::BackupJob, guest: &str) -> bool {
    if job.all_guests {
        !job.exclude.iter().any(|x| x == guest)
    } else {
        job.targets.iter().any(|x| x == guest)
    }
}

/// Guests that no enabled job backs up. `guests` = (id, name).
pub fn unscheduled<'a>(
    guests: &'a [(String, String)],
    jobs: &[bk::BackupJob],
) -> Vec<&'a (String, String)> {
    guests
        .iter()
        .filter(|(id, _)| !jobs.iter().any(|j| j.enabled && job_covers(j, id)))
        .collect()
}

/// An id for "restore as a new guest": one above the highest number in use when all ids are numbers,
/// else the original id with `-restored` (and a counter while that is taken).
pub fn next_free_id(taken: &[String], original: &str) -> String {
    let nums: Vec<u64> = taken.iter().filter_map(|t| t.parse().ok()).collect();
    if !taken.is_empty() && nums.len() == taken.len() {
        return (nums.into_iter().max().unwrap_or(99) + 1).to_string();
    }
    let base = format!("{original}-restored");
    let mut cand = base.clone();
    let mut n = 2;
    while taken.iter().any(|t| t == &cand) {
        cand = format!("{base}-{n}");
        n += 1;
    }
    cand
}

/// `Some(trimmed)` unless blank.
pub fn non_empty(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// What the page shows for a backup storage id (the pool name, not its UUID).
pub fn storage_name(id: &str, storages: &[bk::BackupStorage]) -> String {
    bk::storage_label(id, storages)
}

/// The tone of a job's last result.
pub fn job_state(j: &bk::BackupJob) -> (&'static str, String) {
    match j.last_status.as_deref() {
        Some("failed") => ("failed", "Failed".into()),
        Some("ok") | Some("success") | Some("succeeded") => ("ok", "OK".into()),
        Some("running") => ("running", "Running".into()),
        Some(o) => ("info", o.to_string()),
        None => ("info", "Never run".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hm(h: u32, m: u32) -> String {
        format!("{h}:{m:02}")
    }

    #[test]
    fn cron_in_words() {
        assert_eq!(cron_words("0 2 * * *", &hm), "Every day at 2:00");
        assert_eq!(cron_words("30 14 * * 0", &hm), "Every Sunday at 14:30");
        assert_eq!(
            cron_words("0 4 1 * *", &hm),
            "On the 1st of every month at 4:00"
        );
        assert_eq!(cron_words("0 */6 * * *", &hm), "Every 6 hours");
        assert_eq!(cron_words("*/15 * * * *", &hm), "Every 15 minutes");
        assert_eq!(cron_words("daily", &hm), "Every day");
        // not simple: say the expression, never a wrong sentence
        assert_eq!(cron_words("0 2 * 6 *", &hm), "0 2 * 6 *");
        assert_eq!(cron_words("0 2 1-5 * *", &hm), "0 2 1-5 * *");
    }

    #[test]
    fn who_is_not_covered() {
        let job = |all: bool, t: &[&str], ex: &[&str], on: bool| bk::BackupJob {
            all_guests: all,
            enabled: on,
            targets: t.iter().map(|s| s.to_string()).collect(),
            exclude: ex.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        let g: Vec<(String, String)> = ["1", "2", "3"]
            .iter()
            .map(|i| (i.to_string(), format!("g{i}")))
            .collect();
        let jobs = vec![job(true, &[], &["3"], true), job(false, &["3"], &[], false)];
        let u = unscheduled(&g, &jobs);
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].0, "3");
        assert_eq!(unscheduled(&g, &[]).len(), 3);
    }

    #[test]
    fn restore_ids() {
        let t = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(next_free_id(&t(&["100", "101", "7"]), "100"), "102");
        assert_eq!(next_free_id(&t(&["web", "100"]), "web"), "web-restored");
        assert_eq!(
            next_free_id(&t(&["web", "web-restored"]), "web"),
            "web-restored-2"
        );
    }
}
