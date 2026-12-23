//! User Management Dashboard
//!
//! Complete user management interface for Horcrux enterprise features.
//! Provides CRUD operations for users, role assignments, and bulk operations.

use crate::api;
use leptos::*;
use std::collections::HashSet;

/// User management page component
#[component]
pub fn UsersPage() -> impl IntoView {
    let (users, set_users) = create_signal(Vec::<api::User>::new());
    let (roles, set_roles) = create_signal(Vec::<api::Role>::new());
    let (loading, set_loading) = create_signal(true);
    let (error_message, set_error_message) = create_signal(None::<String>);
    let (success_message, set_success_message) = create_signal(None::<String>);
    let (show_create_form, set_show_create_form) = create_signal(false);
    let (selected_users, set_selected_users) = create_signal(HashSet::<String>::new());
    let (bulk_action_loading, set_bulk_action_loading) = create_signal(false);
    let (editing, set_editing) = create_signal(None::<api::User>);
    // What the logged-in account may do here. Unknown until /auth/me answers,
    // and then only what the role holds: a VM user sees "No permission"
    // instead of the user list, and no admin-only buttons.
    let (me, set_me) = create_signal(None::<api::Me>);
    let can_read = move || {
        me.get()
            .map(|m| m.can_at("Sys.Audit", "/access"))
            .unwrap_or(false)
    };
    let can_modify = move || {
        me.get()
            .map(|m| m.can_at("User.Modify", "/access/users"))
            .unwrap_or(false)
    };

    // Filter and search state
    let (search_term, set_search_term) = create_signal(String::new());
    let (realm_filter, set_realm_filter) = create_signal(String::new());
    let (role_filter, set_role_filter) = create_signal(String::new());
    let (status_filter, set_status_filter) = create_signal(String::new());

    // Load users and roles on mount
    create_effect(move |_| {
        spawn_local(async move {
            set_loading.set(true);
            set_error_message.set(None);

            let me_now = api::get_me().await.ok();
            let readable = me_now
                .as_ref()
                .map(|m| m.can_at("Sys.Audit", "/access"))
                .unwrap_or(true);
            set_me.set(me_now);
            if !readable {
                // the role can't read accounts: don't ask, the page says so
                set_loading.set(false);
                return;
            }

            // Load users and roles in parallel
            let users_result = api::get_users().await;
            let roles_result = api::get_roles().await;

            match (users_result, roles_result) {
                (Ok(users_data), Ok(roles_data)) => {
                    set_users.set(users_data);
                    set_roles.set(roles_data);
                }
                (Err(e), _) | (_, Err(e)) => {
                    set_error_message.set(Some(format!("Failed to load data: {}", e)));
                }
            }

            set_loading.set(false);
        });
    });

    // Filtered users based on search and filters
    let filtered_users = move || {
        let search = search_term.get().to_lowercase();
        let realm_f = realm_filter.get();
        let role_f = role_filter.get();
        let status_f = status_filter.get();

        users
            .get()
            .into_iter()
            .filter(|user| {
                // Search filter
                if !search.is_empty() {
                    let matches_search = user.username.to_lowercase().contains(&search)
                        || user.email.to_lowercase().contains(&search)
                        || user.id.to_lowercase().contains(&search);
                    if !matches_search {
                        return false;
                    }
                }

                // Realm filter
                if !realm_f.is_empty() && realm_f != "all" && user.realm != realm_f {
                    return false;
                }

                // Role filter
                if !role_f.is_empty()
                    && role_f != "all"
                    && user.role != role_f
                    && !user.roles.contains(&role_f)
                {
                    return false;
                }

                // Status filter
                if !status_f.is_empty() && status_f != "all" {
                    let enabled = user.enabled;
                    match status_f.as_str() {
                        "enabled" => {
                            if !enabled {
                                return false;
                            }
                        }
                        "disabled" if enabled => {
                            return false;
                        }
                        _ => {}
                    }
                }

                true
            })
            .collect::<Vec<_>>()
    };

    // Toggle user selection
    let toggle_user_selection = move |user_id: String| {
        set_selected_users.update(|selected| {
            if selected.contains(&user_id) {
                selected.remove(&user_id);
            } else {
                selected.insert(user_id);
            }
        });
    };

    // Select all filtered users
    let select_all_users = move |_| {
        let all_ids: HashSet<String> = filtered_users().into_iter().map(|user| user.id).collect();
        set_selected_users.set(all_ids);
    };

    // Clear selection
    let clear_selection = move |_| {
        set_selected_users.set(HashSet::new());
    };

    // Delete user
    let delete_user = move |user_id: String| {
        spawn_local(async move {
            match api::delete_user(&user_id).await {
                Ok(()) => {
                    // Refresh users list
                    if let Ok(users_data) = api::get_users().await {
                        set_users.set(users_data);
                    }
                }
                Err(e) => {
                    set_error_message.set(Some(format!("Failed to delete user: {}", e)));
                }
            }
        });
    };

    // Toggle user enabled status
    let toggle_user_enabled = move |user_id: String, enabled: bool| {
        spawn_local(async move {
            match api::toggle_user(&user_id, !enabled).await {
                Ok(()) => {
                    // Refresh users list
                    if let Ok(users_data) = api::get_users().await {
                        set_users.set(users_data);
                    }
                }
                Err(e) => {
                    set_error_message.set(Some(format!("Failed to update user: {}", e)));
                }
            }
        });
    };

    // Bulk enable users
    let bulk_enable_users = move |_| {
        let selected = selected_users.get();
        if selected.is_empty() {
            return;
        }

        set_bulk_action_loading.set(true);
        spawn_local(async move {
            let mut success_count = 0;
            let mut error_count = 0;

            for user_id in selected.iter() {
                match api::toggle_user(user_id, true).await {
                    Ok(()) => success_count += 1,
                    Err(_) => error_count += 1,
                }
            }

            // Refresh users list
            if let Ok(users_data) = api::get_users().await {
                set_users.set(users_data);
            }

            set_selected_users.set(HashSet::new());
            set_bulk_action_loading.set(false);

            if error_count > 0 {
                set_error_message.set(Some(format!(
                    "Bulk enable completed: {} succeeded, {} failed",
                    success_count, error_count
                )));
            }
        });
    };

    // Bulk disable users
    let bulk_disable_users = move |_| {
        let selected = selected_users.get();
        if selected.is_empty() {
            return;
        }

        set_bulk_action_loading.set(true);
        spawn_local(async move {
            let mut success_count = 0;
            let mut error_count = 0;

            for user_id in selected.iter() {
                match api::toggle_user(user_id, false).await {
                    Ok(()) => success_count += 1,
                    Err(_) => error_count += 1,
                }
            }

            // Refresh users list
            if let Ok(users_data) = api::get_users().await {
                set_users.set(users_data);
            }

            set_selected_users.set(HashSet::new());
            set_bulk_action_loading.set(false);

            if error_count > 0 {
                set_error_message.set(Some(format!(
                    "Bulk disable completed: {} succeeded, {} failed",
                    success_count, error_count
                )));
            }
        });
    };

    // Get unique realms for filter
    let available_realms = move || {
        let mut realms: HashSet<String> = HashSet::new();
        for user in users.get() {
            realms.insert(user.realm.clone());
        }
        realms.into_iter().collect::<Vec<_>>()
    };

    // Get unique roles for filter
    let available_roles = move || roles.get().into_iter().map(|r| r.name).collect::<Vec<_>>();

    view! {
        <div class="users-management-page">
            <div class="page-header">
                <div class="header-content">
                    <h1>"User Management"</h1>
                    <p class="description">
                        "Manage user accounts, roles, and permissions across all authentication realms"
                    </p>
                </div>

                <div class="header-actions">
                    {move || can_modify().then(|| view! {
                        <button
                            class="btn btn-primary"
                            on:click=move |_| set_show_create_form.set(!show_create_form.get())
                        >
                            <span class="icon">"+"</span>
                            {move || if show_create_form.get() { "Cancel" } else { "Add User" }}
                        </button>
                    })}
                </div>
            </div>

            // Edit panel (opened by a row's edit icon). It used to be rendered
            // inside the "Add User" button, where every click in the form also
            // toggled the create form and the panel was unusable.
            {move || editing.get().map(|u| view! {
                <EditUserPanel
                    user=u
                    on_done=move |changed: bool| {
                        set_editing.set(None);
                        if changed {
                            spawn_local(async move {
                                if let Ok(users_data) = api::get_users().await {
                                    set_users.set(users_data);
                                }
                            });
                        }
                    }
                    on_error=move |msg: String| set_error_message.set(Some(msg))
                />
            })}

            {move || success_message.get().map(|msg| view! {
                <div class="alert alert-success" id="user-created" role="status">{msg}</div>
            })}

            {move || error_message.get().map(|msg| view! {
                <div class="alert alert-error">
                    <span class="alert-icon">"!"</span>
                    <span class="alert-message">{msg}</span>
                    <button
                        class="alert-close"
                        on:click=move |_| set_error_message.set(None)
                    >"x"</button>
                </div>
            })}

            {move || if show_create_form.get() {
                view! {
                    <CreateUserForm
                        roles=roles.get()
                        on_success={
                            let set_show_create_form = set_show_create_form;
                            let set_users = set_users;
                            move |name: String| {
                                set_error_message.set(None);
                                set_success_message.set(Some(format!(
                                    "User {name} created. They can sign in now with the password you set."
                                )));
                                set_show_create_form.set(false);
                                // Refresh users list
                                spawn_local(async move {
                                    if let Ok(users_data) = api::get_users().await {
                                        set_users.set(users_data);
                                    }
                                });
                            }
                        }
                        on_error={
                            let set_error_message = set_error_message;
                            move |msg| set_error_message.set(Some(msg))
                        }
                    />
                }.into_view()
            } else {
                view! { <div></div> }.into_view()
            }}

            <div class="filters-section">
                <div class="search-filter">
                    <input
                        type="text"
                        placeholder="Search users..."
                        prop:value=move || search_term.get()
                        on:input=move |ev| set_search_term.set(event_target_value(&ev))
                        class="search-input"
                    />
                    <span class="search-icon">"🔍"</span>
                </div>

                <div class="dropdown-filters">
                    <select
                        on:change=move |ev| set_realm_filter.set(event_target_value(&ev))
                        class="filter-select"
                        aria-label="Filter by realm"
                    >
                        <option value="">"All Realms"</option>
                        {move || available_realms().into_iter().map(|realm| {
                            view! {
                                <option value={realm.clone()}>{realm}</option>
                            }
                        }).collect_view()}
                    </select>

                    <select
                        on:change=move |ev| set_role_filter.set(event_target_value(&ev))
                        class="filter-select"
                        aria-label="Filter by role"
                    >
                        <option value="">"All Roles"</option>
                        {move || available_roles().into_iter().map(|role| {
                            view! {
                                <option value={role.clone()}>{role}</option>
                            }
                        }).collect_view()}
                    </select>

                    <select
                        on:change=move |ev| set_status_filter.set(event_target_value(&ev))
                        class="filter-select"
                        aria-label="Filter by status"
                    >
                        <option value="">"All Status"</option>
                        <option value="enabled">"Enabled"</option>
                        <option value="disabled">"Disabled"</option>
                    </select>
                </div>
            </div>

            <div class="bulk-actions" style:display=move || {
                if selected_users.get().is_empty() || !can_modify() { "none" } else { "flex" }
            }>
                <div class="bulk-selection-info">
                    <span>{move || format!("{} users selected", selected_users.get().len())}</span>
                    <button class="btn-link" on:click=clear_selection>"Clear"</button>
                </div>

                <div class="bulk-action-buttons">
                    <button
                        class="btn btn-secondary"
                        on:click=bulk_enable_users
                        disabled=move || bulk_action_loading.get()
                    >
                        "Enable Selected"
                    </button>
                    <button
                        class="btn btn-secondary"
                        on:click=bulk_disable_users
                        disabled=move || bulk_action_loading.get()
                    >
                        "Disable Selected"
                    </button>
                </div>
            </div>

            <div class="users-table-container">
                {move || if loading.get() {
                    view! {
                        <div class="loading-container">
                            <div class="spinner"></div>
                            <p>"Loading users..."</p>
                        </div>
                    }.into_view()
                } else if me.get().is_some() && !can_read() {
                    view! {
                        <div class="empty-state">
                            <h3 class="no-permission">"No permission"</h3>
                            <p>"Your role can't view user accounts"</p>
                        </div>
                    }.into_view()
                } else {
                    let filtered = filtered_users();
                    if filtered.is_empty() {
                        view! {
                            <div class="empty-state">
                                <div class="empty-icon">"👤"</div>
                                <h3>"No users found"</h3>
                                <p>"No users match your current filters"</p>
                                <button
                                    class="btn btn-primary"
                                    on:click=move |_| {
                                        set_search_term.set(String::new());
                                        set_realm_filter.set(String::new());
                                        set_role_filter.set(String::new());
                                        set_status_filter.set(String::new());
                                    }
                                >"Clear Filters"</button>
                            </div>
                        }.into_view()
                    } else {
                        view! {
                            <div class="table-container">
                                <table class="users-table">
                                    <thead>
                                        <tr>
                                            <th class="checkbox-column">
                                                <input
                                                    type="checkbox"
                                                    on:change=select_all_users
                                                    prop:checked=move || {
                                                        let selected = selected_users.get();
                                                        let filtered = filtered_users();
                                                        !filtered.is_empty() && filtered.iter().all(|u| selected.contains(&u.id))
                                                    }
                                                />
                                            </th>
                                            <th>"Username"</th>
                                            <th>"Email"</th>
                                            <th>"Role"</th>
                                            <th>"Realm"</th>
                                            <th>"Status"</th>
                                            <th>"Last Login"</th>
                                            <th class="actions-column">"Actions"</th>
                                        </tr>
                                    </thead>
                                    <tbody>
                                        {move || filtered_users().into_iter().map(|user| {
                                            let user_id = user.id.clone();
                                            let user_id_delete = user.id.clone();
                                            let user_id_toggle = user.id.clone();
                                            let user_id_selected = user.id.clone();
                                            let user_id_selected_2 = user.id.clone();
                                            let is_selected_row = move || selected_users.get().contains(&user_id_selected);
                                            let is_selected_checkbox = move || selected_users.get().contains(&user_id_selected_2);
                                            let user_enabled = user.enabled;

                                            view! {
                                                <tr class:selected=is_selected_row>
                                                    <td>
                                                        <input
                                                            type="checkbox"
                                                            prop:checked=is_selected_checkbox
                                                            on:change=move |_| toggle_user_selection(user_id.clone())
                                                        />
                                                    </td>
                                                    <td>
                                                        <div class="user-info">
                                                            <strong>{&user.username}</strong>
                                                            {user.comment.as_ref().map(|comment| {
                                                                // A system-created account says so in a neutral badge (not a warning about the
                                                                // admin's own login); the
                                                                // full note is the tooltip, never raw text next to the name.
                                                                if comment.to_lowercase().contains("deprecated") {
                                                                    view! { <span class="badge badge-info" title=comment.clone()>"Created from ADMIN_PASSWORD"</span> }.into_view()
                                                                } else {
                                                                    view! { <small class="user-comment" title=comment.clone()>{comment.clone()}</small> }.into_view()
                                                                }
                                                            })}
                                                        </div>
                                                    </td>
                                                    <td>{&user.email}</td>
                                                    <td>
                                                        <span class="role-badge">
                                                            {if user.roles.is_empty() { "no grants on /".to_string() } else { user.roles.join(", ") }}
                                                        </span>
                                                        {(!user.groups.is_empty()).then(|| view! {
                                                            <small class="additional-roles">{format!("groups: {}", user.groups.join(", "))}</small>
                                                        })}
                                                    </td>
                                                    <td>
                                                        <span class="realm-badge">{&user.realm}</span>
                                                    </td>
                                                    <td>
                                                        <span class={format!("status-badge {}", if user.enabled { "enabled" } else { "disabled" })}>
                                                            {if user.enabled { "Enabled" } else { "Disabled" }}
                                                        </span>
                                                    </td>
                                                    <td>
                                                        {match user.last_login {
                                                            Some(t) if t > 0 => view! { <crate::utils::Time secs=t/> }.into_view(),
                                                            _ => "Never".into_view(),
                                                        }}
                                                    </td>
                                                    <td class="actions-cell">
                                                        <div class="action-buttons">
                                                            {can_modify().then(|| view! {
                                                            <button
                                                                class="btn-icon"
                                                                title={if user_enabled { "Disable User" } else { "Enable User" }}
                                                                on:click=move |_| toggle_user_enabled(user_id_toggle.clone(), user_enabled)
                                                            >
                                                                {if user_enabled { "⏸" } else { "▶" }}
                                                            </button>
                                                            <button
                                                                class="btn-icon edit-btn"
                                                                title="Edit User"
                                                                on:click={
                                                                    let u = user.clone();
                                                                    move |_| set_editing.set(Some(u.clone()))
                                                                }
                                                            >
                                                                "✏️"
                                                            </button>
                                                            <button
                                                                class="btn-icon delete-btn"
                                                                title="Delete User"
                                                                on:click=move |_| {
                                                                    if web_sys::window()
                                                                        .unwrap()
                                                                        .confirm_with_message(&format!("Delete user '{}'?", user.username))
                                                                        .unwrap_or(false)
                                                                    {
                                                                        delete_user(user_id_delete.clone());
                                                                    }
                                                                }
                                                            >
                                                                "🗑"
                                                            </button>
                                                            })}
                                                        </div>
                                                    </td>
                                                </tr>
                                            }
                                        }).collect_view()}
                                    </tbody>
                                </table>

                                <div class="table-footer">
                                    <div class="table-info">
                                        {move || {
                                            let total = users.get().len();
                                            let filtered_count = filtered_users().len();
                                            if filtered_count != total {
                                                format!("Showing {} of {} users", filtered_count, total)
                                            } else {
                                                format!("{} users total", total)
                                            }
                                        }}
                                    </div>
                                </div>
                            </div>
                        }.into_view()
                    }
                }}
            </div>
        </div>
    }
}

/// Create user form component
#[component]
pub fn CreateUserForm<F, G>(roles: Vec<api::Role>, on_success: F, on_error: G) -> impl IntoView
where
    F: Fn(String) + 'static,
    G: Fn(String) + 'static,
{
    let (username, set_username) = create_signal(String::new());
    let (password, set_password) = create_signal(String::new());
    let (confirm_password, set_confirm_password) = create_signal(String::new());
    let (email, set_email) = create_signal(String::new());
    let (selected_role, set_selected_role) = create_signal(String::new());
    let (realm, set_realm) = create_signal("local".to_string());
    // realms an account can belong to: local + the configured ones
    let (realm_names, set_realm_names) = create_signal(vec!["local".to_string()]);
    spawn_local(async move {
        if let Ok(rs) = api::get_realms().await {
            let mut names = vec!["local".to_string()];
            names.extend(rs.into_iter().map(|r| r.name));
            set_realm_names.set(names);
        }
    });
    let (comment, set_comment) = create_signal(String::new());
    let (creating, set_creating) = create_signal(false);

    // Wrap callbacks in Rc early so they can be cloned into closures
    let on_success_rc = std::rc::Rc::new(on_success);
    let on_error_rc = std::rc::Rc::new(on_error);

    // Why Create is not available yet (shown under the button; None = ready).
    let why_not = move || -> Option<String> {
        let name = username.get();
        let name = name.trim();
        if name.is_empty() {
            return Some("Enter a user name.".into());
        }
        if !valid_account_name(name) {
            return Some("The user name is a Linux account name: 1-32 lower-case letters, digits, _ or -, starting with a letter.".into());
        }
        if password.get().chars().count() < 8 {
            return Some("The password needs at least 8 characters.".into());
        }
        if password.get() != confirm_password.get() {
            return Some("The two passwords are not the same.".into());
        }
        if selected_role.get().is_empty() {
            return Some("Choose a role.".into());
        }
        None
    };
    let is_valid = move || why_not().is_none();

    let on_success_clone = on_success_rc.clone();
    let on_error_clone = on_error_rc.clone();
    let submit_form = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();

        if !is_valid() {
            return;
        }

        let request = api::CreateUserRequest {
            username: username.get().trim().to_string(),
            password: password.get(),
            email: email.get().trim().to_string(),
            role: selected_role.get(),
            realm: realm.get(),
            enabled: true,
            comment: if comment.get().trim().is_empty() {
                None
            } else {
                Some(comment.get().trim().to_string())
            },
        };

        set_creating.set(true);

        let on_success_inner = on_success_clone.clone();
        let on_error_inner = on_error_clone.clone();

        spawn_local(async move {
            let created = request.username.clone();
            match api::create_user(request).await {
                Ok(_) => {
                    on_success_inner(created);
                }
                Err(e) => {
                    on_error_inner(format!("Failed to create user: {}", e));
                }
            }
            set_creating.set(false);
        });
    };

    view! {
        <div class="create-user-form-container">
            <form class="create-user-form" on:submit=submit_form>
                <h2>"Create New User"</h2>

                <div class="form-row">
                    <div class="form-group">
                        <label for="username">"Username *"</label>
                        <input
                            type="text"
                            id="username"
                            prop:value=move || username.get()
                            on:input=move |ev| set_username.set(event_target_value(&ev))
                            placeholder="Enter username (lower case)"
                            autocomplete="off"
                            required
                        />
                    </div>

                    <div class="form-group">
                        <label for="email">"Email"</label>
                        <input
                            type="email"
                            id="email"
                            prop:value=move || email.get()
                            on:input=move |ev| set_email.set(event_target_value(&ev))
                            placeholder="user@example.com (optional)"
                        />
                    </div>
                </div>

                <div class="form-row">
                    <div class="form-group">
                        <label for="password">"Password *"</label>
                        <input
                            type="password" autocomplete="new-password"
                            id="password"
                            prop:value=move || password.get()
                            on:input=move |ev| set_password.set(event_target_value(&ev))
                            placeholder="Enter password"
                            required
                        />
                    </div>

                    <div class="form-group">
                        <label for="confirm-password">"Confirm Password *"</label>
                        <input
                            type="password" autocomplete="new-password"
                            id="confirm-password"
                            prop:value=move || confirm_password.get()
                            on:input=move |ev| set_confirm_password.set(event_target_value(&ev))
                            placeholder="Confirm password"
                            required
                            class:error=move || !password.get().is_empty() && !confirm_password.get().is_empty() && password.get() != confirm_password.get()
                        />
                        {move || if !password.get().is_empty() && !confirm_password.get().is_empty() && password.get() != confirm_password.get() {
                            view! {
                                <small class="error-text">"Passwords do not match"</small>
                            }.into_view()
                        } else {
                            view! {}.into_view()
                        }}
                    </div>
                </div>

                <div class="form-row">
                    <div class="form-group">
                        <label for="role">"Role *"</label>
                        <select
                            id="role"
                            prop:value=move || selected_role.get()
                            on:change=move |ev| set_selected_role.set(event_target_value(&ev))
                            required
                        >
                            <option value="">"Select a role"</option>
                            {roles.into_iter().map(|role| {
                                view! {
                                    <option value={role.name.clone()}>
                                        {format!("{} - {}", role.name, role.description)}
                                    </option>
                                }
                            }).collect_view()}
                        </select>
                    </div>

                    <div class="form-group">
                        <label for="realm">"Account type"</label>
                        <select
                            id="realm"
                            prop:value=move || realm.get()
                            on:change=move |ev| set_realm.set(event_target_value(&ev))
                        >
                            {move || realm_names.get().into_iter().map(|r| {
                                let label = if r == "local" { "System user on this node (Linux account)".to_string() } else { r.clone() };
                                view! { <option value=r.clone()>{label}</option> }
                            }).collect_view()}
                        </select>
                    </div>
                </div>

                <div class="form-group">
                    <label for="comment">"Comment"</label>
                    <textarea
                        id="comment"
                        prop:value=move || comment.get()
                        on:input=move |ev| set_comment.set(event_target_value(&ev))
                        placeholder="Optional user description or notes"
                        rows="3"
                    ></textarea>
                </div>

                <div class="form-actions">
                    <button
                        type="submit"
                        class="btn btn-primary"
                        id="create-user-submit"
                        disabled=move || creating.get() || !is_valid()
                        title=move || why_not().unwrap_or_default()
                    >
                        {move || if creating.get() { "Creating..." } else { "Create User" }}
                    </button>
                    {move || why_not().map(|why| view! { <small class="form-help" id="create-user-why">{why}</small> })}
                </div>
            </form>
        </div>
    }
}

/// A Linux account name as Add User creates it.
fn valid_account_name(name: &str) -> bool {
    let mut c = name.chars();
    matches!(c.next(), Some(f) if f.is_ascii_lowercase() || f == '_')
        && name.len() <= 32
        && c.all(|x| x.is_ascii_lowercase() || x.is_ascii_digit() || x == '_' || x == '-')
}

/// Edit an account: email, comment, required second factor, groups, and a
/// password reset (local accounts).
#[component]
pub fn EditUserPanel<F, G>(user: api::User, on_done: F, on_error: G) -> impl IntoView
where
    F: Fn(bool) + Clone + 'static,
    G: Fn(String) + Clone + 'static,
{
    let (email, set_email) = create_signal(user.email.clone());
    let (comment, set_comment) = create_signal(user.comment.clone().unwrap_or_default());
    let (tfa, set_tfa) = create_signal(user.tfa_required);
    let (groups, set_groups) = create_signal(user.groups.join(", "));
    let (new_pw, set_new_pw) = create_signal(String::new());
    // system accounts: the role is the host group they are in
    let system = user.realm == "pam";
    let current_role = user.roles.first().cloned().unwrap_or_default();
    let (role, set_role) = create_signal(current_role.clone());
    let (role_names, set_role_names) = create_signal(Vec::<(String, String)>::new());
    if system {
        spawn_local(async move {
            if let Ok(rs) = api::get_roles().await {
                set_role_names.set(rs.into_iter().map(|r| (r.name, r.description)).collect());
            }
        });
    }
    let id = user.id.clone();
    // the password can be reset for Horcrux-only accounts and for system accounts
    let local = user.realm == "local" || user.realm == "pam";
    let done_cancel = on_done.clone();

    let save = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let id = id.clone();
        let on_done = on_done.clone();
        let on_error = on_error.clone();
        let groups: Vec<String> = groups
            .get()
            .split(',')
            .map(|g| g.trim().to_string())
            .filter(|g| !g.is_empty())
            .collect();
        let req = api::UpdateUserRequest {
            email: Some(email.get()),
            role: None,
            enabled: None,
            comment: Some(comment.get()),
        };
        let tfa_required = tfa.get();
        let pw = new_pw.get();
        let new_role = role.get();
        let role_changed = system && !new_role.is_empty() && new_role != current_role;
        spawn_local(async move {
            let result = async {
                api::update_user(&id, req).await?;
                if role_changed {
                    api::set_system_role(&id, &new_role).await?;
                }
                api::set_user_tfa_required(&id, tfa_required).await?;
                api::set_user_groups(&id, groups).await?;
                if !pw.is_empty() {
                    api::admin_set_password(&id, pw).await?;
                }
                Ok::<(), api::ApiError>(())
            }
            .await;
            match result {
                Ok(()) => on_done(true),
                Err(e) => on_error(format!("Failed to update user: {}", e)),
            }
        });
    };

    view! {
        <div class="create-user-form-container" id="edit-user-panel">
            <form class="create-user-form" on:submit=save>
                <h2>{format!("Edit {}", user.username)}</h2>
                <div class="form-group">
                    <label>"Email"</label>
                    <input type="email" id="edit-email" prop:value=email on:input=move |ev| set_email.set(event_target_value(&ev))/>
                </div>
                <div class="form-group">
                    <label>"Comment"</label>
                    <input type="text" id="edit-comment" prop:value=comment on:input=move |ev| set_comment.set(event_target_value(&ev))/>
                </div>
                <div class="form-group">
                    <label>"Groups (comma separated)"</label>
                    <input type="text" id="edit-groups" prop:value=groups on:input=move |ev| set_groups.set(event_target_value(&ev))/>
                </div>
                {system.then(|| view! {
                    <div class="form-group">
                        <label for="edit-role">"Role"</label>
                        <select id="edit-role" prop:value=move || role.get()
                            on:change=move |ev| set_role.set(event_target_value(&ev))>
                            {move || {
                                let cur = role.get();
                                let mut names = role_names.get();
                                if !cur.is_empty() && !names.iter().any(|(n, _)| *n == cur) {
                                    names.insert(0, (cur.clone(), String::new()));
                                }
                                names.into_iter().map(|(n, d)| {
                                    let sel = n == cur;
                                    view! { <option value=n.clone() selected=sel>{if d.is_empty() { n.clone() } else { format!("{n} - {d}") }}</option> }
                                }).collect_view()
                            }}
                        </select>
                    </div>
                })}
                <label class="checkbox">
                    <input type="checkbox" id="edit-tfa-required" prop:checked=tfa on:change=move |_| set_tfa.update(|v| *v = !*v)/>
                    " Require a second factor"
                </label>
                {local.then(|| view! {
                    <div class="form-group">
                        <label>"New password (leave empty to keep)"</label>
                        <input type="password" id="edit-password" autocomplete="new-password"
                            prop:value=new_pw on:input=move |ev| set_new_pw.set(event_target_value(&ev))/>
                    </div>
                })}
                <div class="form-actions">
                    <button type="submit" class="btn btn-primary" id="edit-save">"Save"</button>
                    <button type="button" class="btn" on:click=move |_| done_cancel(false)>"Cancel"</button>
                </div>
            </form>
        </div>
    }
}
