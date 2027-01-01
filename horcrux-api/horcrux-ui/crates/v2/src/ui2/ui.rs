//! App-wide UI state shared by the shell and every page: toasts, the open menu, the open dialog, the palette, the
//! shortcut sheet, the tree drawer and the task dock. One context; lanes call `use_ui()` and never create their own
//! overlays.

use leptos::*;

#[derive(Clone, PartialEq, Debug)]
pub struct Toast {
    pub id: u32,
    pub text: String,
    /// "ok" | "bad" | "info"
    pub kind: &'static str,
}

#[derive(Clone)]
pub enum MenuEntry {
    Label(String),
    Sep,
    Item(MenuItem),
}

#[derive(Clone)]
pub struct MenuItem {
    pub text: String,
    pub icon: Option<&'static str>,
    pub hint: Option<String>,
    pub danger: bool,
    pub disabled: bool,
    pub run: Callback<()>,
}

impl MenuItem {
    pub fn new(text: impl Into<String>, run: impl Fn() + 'static) -> Self {
        let run = Callback::new(move |_| run());
        Self {
            text: text.into(),
            icon: None,
            hint: None,
            danger: false,
            disabled: false,
            run,
        }
    }
    pub fn icon(mut self, i: &'static str) -> Self {
        self.icon = Some(i);
        self
    }
    pub fn hint(mut self, h: impl Into<String>) -> Self {
        self.hint = Some(h.into());
        self
    }
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
    pub fn disabled(mut self, d: bool) -> Self {
        self.disabled = d;
        self
    }
}

#[derive(Clone)]
pub struct MenuState {
    /// Anchor rectangle: left, top, right, bottom (viewport px).
    pub anchor: (f64, f64, f64, f64),
    pub align_right: bool,
    pub items: Vec<MenuEntry>,
}

/// A dialog says what will happen before it happens.
#[derive(Clone)]
pub struct DialogSpec {
    pub title: String,
    /// The consequence in plain words: what changes, what is lost, what can be undone.
    pub body: String,
    pub confirm: String,
    pub danger: bool,
    pub on_confirm: Callback<()>,
}

/// What a palette entry does.
#[derive(Clone)]
pub enum Action {
    /// Go to a path (a v2 page in the app, anything else as a full page load).
    Go(String),
    Run(Callback<()>),
}

/// One entry of the command palette (Ctrl K). Pages add their own verbs with `ui.add_commands`.
#[derive(Clone)]
pub struct Command {
    pub group: &'static str,
    pub title: String,
    pub sub: Option<String>,
    pub icon: &'static str,
    /// Extra words that find it ("backup now", "snapshot").
    pub keywords: String,
    pub action: Action,
}

impl Command {
    pub fn go(
        group: &'static str,
        title: impl Into<String>,
        icon: &'static str,
        path: impl Into<String>,
    ) -> Self {
        Self {
            group,
            title: title.into(),
            sub: None,
            icon,
            keywords: String::new(),
            action: Action::Go(path.into()),
        }
    }
    pub fn run(
        group: &'static str,
        title: impl Into<String>,
        icon: &'static str,
        f: impl Fn() + 'static,
    ) -> Self {
        Self {
            group,
            title: title.into(),
            sub: None,
            icon,
            keywords: String::new(),
            action: Action::Run(Callback::new(move |_| f())),
        }
    }
    pub fn with_sub(mut self, s: impl Into<String>) -> Self {
        self.sub = Some(s.into());
        self
    }
    pub fn keys(mut self, k: impl Into<String>) -> Self {
        self.keywords = k.into();
        self
    }
}

#[derive(Clone, Copy)]
pub struct Ui {
    pub toasts: RwSignal<Vec<Toast>>,
    pub menu: RwSignal<Option<MenuState>>,
    pub dialog: RwSignal<Option<DialogSpec>>,
    pub palette: RwSignal<bool>,
    pub help: RwSignal<bool>,
    pub tree_open: RwSignal<bool>,
    pub tree_hidden: RwSignal<bool>,
    pub dock_open: RwSignal<bool>,
    /// Verbs and pages that pages add to the palette (the shell adds the common ones).
    pub extra_commands: RwSignal<Vec<Command>>,
    /// Shortcuts a page adds to the ? sheet: (keys, what).
    pub extra_shortcuts: RwSignal<Vec<(String, String)>>,
    /// Counts on rail items that need a person (key = rail key: "updates", "backups"...). Lanes set their own.
    pub badges: RwSignal<std::collections::HashMap<&'static str, u32>>,
    next_id: RwSignal<u32>,
}

impl Ui {
    pub fn toast(&self, text: impl Into<String>, kind: &'static str) {
        let Some(id) = self.next_id.try_get_untracked() else {
            return;
        };
        let id = id + 1;
        self.next_id.set(id);
        self.toasts.update(|t| {
            t.push(Toast {
                id,
                text: text.into(),
                kind,
            })
        });
        let toasts = self.toasts;
        set_timeout(
            move || toasts.update(|t| t.retain(|x| x.id != id)),
            std::time::Duration::from_millis(if kind == "bad" { 7000 } else { 3600 }),
        );
    }
    pub fn ok(&self, text: impl Into<String>) {
        self.toast(text, "ok")
    }
    pub fn info(&self, text: impl Into<String>) {
        self.toast(text, "info")
    }
    pub fn bad(&self, text: impl Into<String>) {
        self.toast(text, "bad")
    }
    pub fn menu_at(&self, el: &web_sys::Element, items: Vec<MenuEntry>, align_right: bool) {
        let r = el.get_bounding_client_rect();
        self.menu.set(Some(MenuState {
            anchor: (r.left(), r.top(), r.right(), r.bottom()),
            align_right,
            items,
        }));
    }
    /// Add palette entries owned by `owner` (replaces that owner's earlier entries; call again on change).
    pub fn add_commands(&self, cmds: Vec<Command>) {
        self.extra_commands.update(|c| c.extend(cmds));
    }
    pub fn confirm(&self, spec: DialogSpec) {
        self.dialog.set(Some(spec));
    }
    /// Close the topmost layer; true when something was closed.
    pub fn escape(&self) -> bool {
        if self.dialog.get_untracked().is_some() {
            self.dialog.set(None);
        } else if self.palette.get_untracked() {
            self.palette.set(false);
        } else if self.help.get_untracked() {
            self.help.set(false);
        } else if self.menu.get_untracked().is_some() {
            self.menu.set(None);
        } else if self.tree_open.get_untracked() {
            self.tree_open.set(false);
        } else {
            return false;
        }
        true
    }
}

pub fn provide() -> Ui {
    let ui = Ui {
        toasts: create_rw_signal(Vec::new()),
        menu: create_rw_signal(None),
        dialog: create_rw_signal(None),
        palette: create_rw_signal(false),
        help: create_rw_signal(false),
        tree_open: create_rw_signal(false),
        tree_hidden: create_rw_signal(false),
        dock_open: create_rw_signal(false),
        extra_commands: create_rw_signal(Vec::new()),
        extra_shortcuts: create_rw_signal(Vec::new()),
        badges: create_rw_signal(Default::default()),
        next_id: create_rw_signal(0),
    };
    provide_context(ui);
    ui
}

pub fn use_ui() -> Ui {
    use_context::<Ui>().expect("ui2::ui::provide() must run first")
}
