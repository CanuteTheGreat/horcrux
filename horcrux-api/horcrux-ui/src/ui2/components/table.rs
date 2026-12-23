//! Data table: sortable columns, row selection with a bulk bar, row actions on hover, cards on a phone.
//! A column sorts by the very value it shows (`sort` is written next to `render`), so what you see is what is ordered.

use leptos::*;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::rc::Rc;

/// Per-row buttons: given the row, returns the cell content.
pub type RowActions<T> = Rc<dyn Fn(&T) -> View>;

pub struct Col<T: 'static> {
    pub id: &'static str,
    pub title: &'static str,
    pub render: Rc<dyn Fn(&T) -> View>,
    /// Orders two rows by the value this column shows. `None` = not sortable.
    pub sort: Option<fn(&T, &T) -> Ordering>,
    /// Dropped from the phone card.
    pub hide_phone: bool,
    pub right: bool,
}

impl<T: 'static> Col<T> {
    pub fn new(
        id: &'static str,
        title: &'static str,
        render: impl Fn(&T) -> View + 'static,
    ) -> Self {
        Self {
            id,
            title,
            render: Rc::new(render),
            sort: None,
            hide_phone: false,
            right: false,
        }
    }
    pub fn sort(mut self, f: fn(&T, &T) -> Ordering) -> Self {
        self.sort = Some(f);
        self
    }
    pub fn hide_phone(mut self) -> Self {
        self.hide_phone = true;
        self
    }
    pub fn right(mut self) -> Self {
        self.right = true;
        self
    }
}

/// Sort state: column id and ascending flag.
pub type SortState = (&'static str, bool);

#[component]
pub fn DataTable<T: Clone + 'static>(
    #[prop(into)] rows: Signal<Vec<T>>,
    cols: Vec<Col<T>>,
    key: fn(&T) -> String,
    sort: RwSignal<SortState>,
    #[prop(optional)] selected: Option<RwSignal<HashSet<String>>>,
    #[prop(optional)] actions: Option<RowActions<T>>,
    #[prop(optional)] bulk: Option<Rc<dyn Fn(Vec<T>) -> View>>,
    #[prop(optional)] empty: Option<ChildrenFn>,
    #[prop(optional, into)] testid: Option<String>,
    #[prop(optional, into)] label: String,
) -> impl IntoView {
    let cols = Rc::new(cols);
    let sorted = {
        let cols = cols.clone();
        Signal::derive(move || {
            let mut v = rows.get();
            let (cid, asc) = sort.get();
            if let Some(f) = cols.iter().find(|c| c.id == cid).and_then(|c| c.sort) {
                v.sort_by(|a, b| if asc { f(a, b) } else { f(b, a) });
            }
            v
        })
    };
    let all_checked = move || {
        selected.is_some_and(|s| {
            let r = sorted.get();
            !r.is_empty() && s.with(|set| r.iter().all(|x| set.contains(&key(x))))
        })
    };
    let head_cols = cols.clone();
    let body_cols = cols.clone();
    let bulk_view = bulk.clone();
    view! {
        {move || selected.zip(bulk_view.clone()).and_then(|(sel, b)| {
            let chosen: Vec<T> = sorted.get().into_iter().filter(|x| sel.with(|s| s.contains(&key(x)))).collect();
            (!chosen.is_empty()).then(|| view! {
                <div class="bulk" data-testid="bulk-bar"><b>{format!("{} selected", chosen.len())}</b><span class="grow"></span>{b(chosen)}
                    <button class="btn sm ghost" type="button" on:click=move |_| sel.set(HashSet::new())>"Clear"</button></div>
            })
        })}
        <div class="tw"><table class="tbl cards" data-testid=testid aria-label=label>
            <thead><tr>
                {selected.map(|sel| view! {
                    <th style="width:30px"><input type="checkbox" class="cb" aria-label="Select all shown" prop:checked=all_checked
                        on:change=move |e| {
                            let on = event_target_checked(&e);
                            let keys: Vec<String> = sorted.get_untracked().iter().map(key).collect();
                            sel.update(|s| for k in keys { if on { s.insert(k); } else { s.remove(&k); } });
                        }/></th>
                })}
                {head_cols.iter().map(|c| {
                    let (id, title, sortable) = (c.id, c.title, c.sort.is_some());
                    view! {
                        <th class:s=sortable class:hp=c.hide_phone class:right=c.right
                            aria-sort=move || { let (cid, asc) = sort.get(); if cid == id { if asc { "ascending" } else { "descending" } } else { "none" } }
                            on:click=move |_| if sortable { sort.update(|s| *s = if s.0 == id { (id, !s.1) } else { (id, true) }) }>
                            {title}
                            {move || { let (cid, asc) = sort.get(); (cid == id).then_some(if asc { " ↑" } else { " ↓" }) }}
                        </th>
                    }
                }).collect_view()}
                {actions.as_ref().map(|_| view! { <th></th> })}
            </tr></thead>
            <tbody>
                {move || sorted.get().into_iter().map(|row| {
                    let k = key(&row);
                    let kk = k.clone();
                    let cells = body_cols.iter().map(|c| {
                        let v = (c.render)(&row);
                        view! { <td class:hp=c.hide_phone class:right=c.right>{v}</td> }
                    }).collect_view();
                    let act = actions.as_ref().map(|a| view! { <td class="act"><span class="rowact">{a(&row)}</span></td> });
                    view! {
                        <tr class:sel=move || selected.is_some_and(|s| s.with(|x| x.contains(&k)))>
                            {selected.map(|sel| { let k2 = kk.clone(); let k4 = kk.clone(); view! {
                                <td><input type="checkbox" class="cb" aria-label="Select row"
                                    prop:checked=move || sel.with(|s| s.contains(&k2))
                                    on:change=move |e| { let on = event_target_checked(&e); let k3 = k4.clone(); sel.update(|s| { if on { s.insert(k3); } else { s.remove(&k3); } }) }/></td>
                            } })}
                            {cells}
                            {act}
                        </tr>
                    }
                }).collect_view()}
            </tbody>
        </table></div>
        {move || sorted.with(|r| r.is_empty()).then(|| empty.as_ref().map(|e| e()))}
    }
}
