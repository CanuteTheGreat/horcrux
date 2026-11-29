use crate::api::*;
use leptos::*;
use wasm_bindgen::JsCast;

#[component]
pub fn MetricsExplorerPage() -> impl IntoView {
    let (available_metrics, set_available_metrics) = create_signal(Vec::<MetricDefinition>::new());
    let (query_results, set_query_results) = create_signal(Vec::<MetricResult>::new());
    let (loading, set_loading) = create_signal(false);
    let (error_message, set_error_message) = create_signal(None::<String>);
    let (success_message, set_success_message) = create_signal(None::<String>);

    // Query state
    let (current_query, set_current_query) = create_signal(String::new());
    let (time_range, set_time_range) = create_signal("1h".to_string());
    let (refresh_interval, set_refresh_interval) = create_signal(0);
    let (auto_refresh, set_auto_refresh) = create_signal(false);
    let (query_mode, set_query_mode) = create_signal("builder".to_string());

    // Query builder state
    let (selected_metric, set_selected_metric) = create_signal(String::new());
    let (metric_filters, set_metric_filters) =
        create_signal(std::collections::HashMap::<String, String>::new());
    let (aggregation_function, set_aggregation_function) = create_signal("avg".to_string());
    let (group_by_labels, set_group_by_labels) = create_signal(Vec::<String>::new());

    // UI state
    let (show_query_history, set_show_query_history) = create_signal(false);
    let (show_save_dialog, set_show_save_dialog) = create_signal(false);
    let (chart_type, set_chart_type) = create_signal("line".to_string());
    let (show_raw_data, set_show_raw_data) = create_signal(false);

    // Build PromQL query from builder components - defined early for use in actions
    let build_promql_query = move || -> String {
        if selected_metric.get().is_empty() {
            return String::new();
        }

        let mut query = selected_metric.get();

        // Add filters
        if !metric_filters.get().is_empty() {
            let filters: Vec<String> = metric_filters
                .get()
                .iter()
                .map(|(k, v)| format!("{}=\"{}\"", k, v))
                .collect();
            query = format!("{}{{ {} }}", query, filters.join(", "));
        }

        // Add aggregation
        if aggregation_function.get() != "none" {
            if group_by_labels.get().is_empty() {
                query = format!("{}({})", aggregation_function.get(), query);
            } else {
                query = format!(
                    "{}({}) by ({})",
                    aggregation_function.get(),
                    query,
                    group_by_labels.get().join(", ")
                );
            }
        }

        query
    };

    // Parse time range string to start/end times - defined early for use in actions
    let parse_time_range =
        move |range: &str| -> (chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>) {
            let end_time = chrono::Utc::now();
            let start_time = match range {
                "5m" => end_time - chrono::Duration::minutes(5),
                "15m" => end_time - chrono::Duration::minutes(15),
                "30m" => end_time - chrono::Duration::minutes(30),
                "1h" => end_time - chrono::Duration::hours(1),
                "3h" => end_time - chrono::Duration::hours(3),
                "6h" => end_time - chrono::Duration::hours(6),
                "12h" => end_time - chrono::Duration::hours(12),
                "1d" => end_time - chrono::Duration::days(1),
                "3d" => end_time - chrono::Duration::days(3),
                "7d" => end_time - chrono::Duration::days(7),
                _ => end_time - chrono::Duration::hours(1),
            };
            (start_time, end_time)
        };

    // Save query to history helper - stub that doesn't actually save for now
    let save_query_to_history = move |_query: String, _time_range: String| {
        // In a full implementation, this would save to the backend
        // For now, we just log it
    };

    // Load available metrics
    let load_metrics = create_action(move |_: &()| async move {
        set_loading.set(true);
        set_error_message.set(None);

        match get_available_metrics().await {
            Ok(metrics) => set_available_metrics.set(metrics),
            Err(e) => set_error_message.set(Some(format!("Failed to load metrics: {}", e))),
        }

        set_loading.set(false);
    });

    // Execute query
    let execute_query = create_action(move |_: &()| async move {
        let query = if query_mode.get() == "builder" {
            build_promql_query()
        } else {
            current_query.get()
        };

        if query.is_empty() {
            set_error_message.set(Some("Please enter a query".to_string()));
            return;
        }

        set_loading.set(true);
        set_error_message.set(None);

        // Parse time range
        let (start_time, end_time) = parse_time_range(&time_range.get());

        let query_request = MetricQuery {
            metric: query.clone(),
            labels: std::collections::HashMap::new(),
            start_time: Some(start_time),
            end_time: Some(end_time),
            step: 60, // 1 minute step
        };

        match query_metrics(query_request).await {
            Ok(results) => {
                set_query_results.set(vec![results]);
                save_query_to_history(query, time_range.get());
            }
            Err(e) => set_error_message.set(Some(format!("Query failed: {}", e))),
        }

        set_loading.set(false);
    });

    // Helper functions
    let add_filter = move |key: String, value: String| {
        set_metric_filters.update(|filters| {
            filters.insert(key, value);
        });
    };

    let remove_filter = move |key: String| {
        set_metric_filters.update(|filters| {
            filters.remove(&key);
        });
    };

    let add_group_by = move |label: String| {
        if !label.is_empty() && !group_by_labels.get().contains(&label) {
            set_group_by_labels.update(|labels| {
                labels.push(label);
            });
        }
    };

    let remove_group_by = move |label: String| {
        set_group_by_labels.update(|labels| {
            labels.retain(|l| l != &label);
        });
    };

    // Auto-refresh setup
    create_effect(move |_| {
        if auto_refresh.get() && refresh_interval.get() > 0 {
            use wasm_bindgen::prelude::*;
            use wasm_bindgen::JsCast;

            let closure = Closure::wrap(Box::new(move || {
                if auto_refresh.get() {
                    execute_query.dispatch(());
                }
            }) as Box<dyn Fn()>);

            web_sys::window()
                .unwrap()
                .set_interval_with_callback_and_timeout_and_arguments_0(
                    closure.as_ref().unchecked_ref(),
                    (refresh_interval.get() * 1000) as i32,
                )
                .unwrap();

            closure.forget();
        }
    });

    // Update current query when builder changes
    create_effect(move |_| {
        if query_mode.get() == "builder" {
            set_current_query.set(build_promql_query());
        }
    });

    // Clear messages after delay
    let clear_messages = move || {
        set_timeout(
            move || {
                set_success_message.set(None);
                set_error_message.set(None);
            },
            std::time::Duration::from_secs(5),
        );
    };

    // Initial load
    create_effect(move |_| {
        load_metrics.dispatch(());
    });

    view! {
        <div class="metrics-explorer-page">
            <div class="page-header">
                <div class="header-title">
                    <h1>"Metrics Explorer"</h1>
                    <p class="header-subtitle">"Query and visualize metrics with advanced PromQL support"</p>
                </div>
                <div class="header-actions">
                    <button
                        class="btn btn-secondary"
                        on:click=move |_| load_metrics.dispatch(())
                        disabled=loading
                    >
                        "Refresh Metrics"
                    </button>
                    <button
                        class="btn btn-outline"
                        on:click=move |_| set_show_query_history.update(|h| *h = !*h)
                    >
                        "Query History"
                    </button>
                    <button
                        class="btn btn-primary"
                        on:click=move |_| execute_query.dispatch(())
                        disabled=move || loading.get() || current_query.get().is_empty()
                    >
                        "Execute Query"
                    </button>
                </div>
            </div>

            {move || error_message.get().map(|msg| {
                clear_messages();
                view! {
                    <div class="alert alert-error">{msg}</div>
                }
            })}

            {move || success_message.get().map(|msg| {
                clear_messages();
                view! {
                    <div class="alert alert-success">{msg}</div>
                }
            })}

            <div class="metrics-query-panel">
                <div class="query-controls">
                    <div class="query-mode-selector" role="group" aria-labelledby="metrics-query-mode-caption">
                        <span class="group-label" id="metrics-query-mode-caption">"Query Mode:"</span>
                        <div class="mode-toggle">
                            <button
                                class={format!("btn btn-xs {}", if query_mode.get() == "builder" { "btn-primary" } else { "btn-secondary" })}
                                on:click=move |_| set_query_mode.set("builder".to_string())
                            >
                                "Query Builder"
                            </button>
                            <button
                                class={format!("btn btn-xs {}", if query_mode.get() == "raw" { "btn-primary" } else { "btn-secondary" })}
                                on:click=move |_| set_query_mode.set("raw".to_string())
                            >
                                "Raw PromQL"
                            </button>
                        </div>
                    </div>

                    <div class="time-controls">
                        <label for="metrics-time-range">"Time range"</label>
                        <select
                            id="metrics-time-range"
                            prop:value=time_range
                            on:change=move |ev| set_time_range.set(event_target_value(&ev))
                        >
                            <option value="5m">"Last 5 minutes"</option>
                            <option value="15m">"Last 15 minutes"</option>
                            <option value="30m">"Last 30 minutes"</option>
                            <option value="1h">"Last 1 hour"</option>
                            <option value="3h">"Last 3 hours"</option>
                            <option value="6h">"Last 6 hours"</option>
                            <option value="12h">"Last 12 hours"</option>
                            <option value="1d">"Last 1 day"</option>
                            <option value="3d">"Last 3 days"</option>
                            <option value="7d">"Last 7 days"</option>
                        </select>
                    </div>

                    <div class="refresh-controls">
                        <label class="checkbox-label">
                            <input
                                type="checkbox"
                                prop:checked=auto_refresh
                                on:input=move |ev| set_auto_refresh.set(event_target_checked(&ev))
                            />
                            " Auto-refresh"
                        </label>
                        {move || if auto_refresh.get() {
                            view! {
                                <select
                                    prop:value=move || refresh_interval.get().to_string()
                                    on:change=move |ev| {
                                        if let Ok(interval) = event_target_value(&ev).parse::<u32>() {
                                            set_refresh_interval.set(interval);
                                        }
                                    }
                                >
                                    <option value="0">"Select interval"</option>
                                    <option value="5">"5 seconds"</option>
                                    <option value="10">"10 seconds"</option>
                                    <option value="30">"30 seconds"</option>
                                    <option value="60">"1 minute"</option>
                                    <option value="300">"5 minutes"</option>
                                </select>
                            }.into_view()
                        } else {
                            view! { <div></div> }.into_view()
                        }}
                    </div>
                </div>

                {move || if query_mode.get() == "builder" {
                    view! {
                        <div class="query-builder">
                            <div class="builder-section">
                                <h3>"Metric Selection"</h3>
                                <div class="metric-selector">
                                    <label for="metrics-metric">"Metric"</label>
                                    <select
                                        id="metrics-metric"
                                        prop:value=selected_metric
                                        on:change=move |ev| set_selected_metric.set(event_target_value(&ev))
                                    >
                                        <option value="">"Select a metric"</option>
                                        {available_metrics.get().into_iter().map(|metric| {
                                            let metric_name = metric.name.clone();
                                            let metric_name_val = metric.name.clone();
                                            let metric_description = metric.description.clone();
                                            view! {
                                                <option value={metric_name_val}>
                                                    {metric_name}" - "{metric_description}
                                                </option>
                                            }
                                        }).collect::<Vec<_>>()}
                                    </select>
                                </div>

                                {move || if !selected_metric.get().is_empty() {
                                    if let Some(metric) = available_metrics.get().iter().find(|m| m.name == selected_metric.get()) {
                                        view! {
                                            <div class="metric-info">
                                                <div class="metric-details">
                                                    <span class="metric-type">"Type: "{&metric.metric_type}</span>
                                                    <span class="metric-unit">"Unit: "{metric.unit.clone().unwrap_or_else(|| "N/A".to_string())}</span>
                                                </div>
                                                <div class="available-labels">
                                                    <span class="group-label">"Available Labels:"</span>
                                                    <div class="labels-list">
                                                        {metric.labels.clone().into_iter().map(|label| view! {
                                                            <span class="label-tag">{label}</span>
                                                        }).collect::<Vec<_>>()}
                                                    </div>
                                                </div>
                                            </div>
                                        }.into_view()
                                    } else {
                                        view! { <div></div> }.into_view()
                                    }
                                } else {
                                    view! { <div></div> }.into_view()
                                }}
                            </div>

                            <div class="builder-section">
                                <h3>"Filters"</h3>
                                <div class="filters-container">
                                    {metric_filters.get().into_iter().collect::<Vec<_>>().into_iter().map(|(key, value)| {
                                        let key_clone = key.clone();
                                        let key_display = key.clone();
                                        let value_display = value.clone();
                                        view! {
                                            <div class="filter-item">
                                                <span class="filter-key">{key_display}</span>
                                                <span class="filter-operator">"="</span>
                                                <span class="filter-value">"\"{value_display}\""</span>
                                                <button
                                                    class="btn btn-xs btn-danger"
                                                    on:click=move |_| remove_filter(key_clone.clone())
                                                >
                                                    "x"
                                                </button>
                                            </div>
                                        }
                                    }).collect::<Vec<_>>()}

                                    <div class="add-filter">
                                        <input
                                            type="text"
                                            aria-label="Filter label" placeholder="label"
                                            class="filter-key-input"
                                            id="filter-key-input"
                                        />
                                        <span>=</span>
                                        <input
                                            type="text"
                                            aria-label="Filter value" placeholder="value"
                                            class="filter-value-input"
                                            id="filter-value-input"
                                        />
                                        <button
                                            class="btn btn-xs btn-secondary"
                                            on:click=move |_| {
                                                if let Some(window) = web_sys::window() {
                                                    if let Some(document) = window.document() {
                                                        if let (Some(key_element), Some(value_element)) = (
                                                            document.get_element_by_id("filter-key-input"),
                                                            document.get_element_by_id("filter-value-input")
                                                        ) {
                                                            if let (Ok(key_input), Ok(value_input)) = (
                                                                key_element.dyn_into::<web_sys::HtmlInputElement>(),
                                                                value_element.dyn_into::<web_sys::HtmlInputElement>()
                                                            ) {
                                                                let key = key_input.value();
                                                                let value = value_input.value();
                                                                if !key.is_empty() && !value.is_empty() {
                                                                    add_filter(key, value);
                                                                    key_input.set_value("");
                                                                    value_input.set_value("");
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        >
                                            "Add Filter"
                                        </button>
                                    </div>
                                </div>
                            </div>

                            <div class="builder-section">
                                <h3>"Aggregation"</h3>
                                <div class="aggregation-controls">
                                    <label for="metrics-function">"Function"</label>
                                    <select
                                        id="metrics-function"
                                        prop:value=aggregation_function
                                        on:change=move |ev| set_aggregation_function.set(event_target_value(&ev))
                                    >
                                        <option value="none">"None"</option>
                                        <option value="avg">"avg() - Average"</option>
                                        <option value="sum">"sum() - Sum"</option>
                                        <option value="min">"min() - Minimum"</option>
                                        <option value="max">"max() - Maximum"</option>
                                        <option value="count">"count() - Count"</option>
                                    </select>

                                    {move || if aggregation_function.get() != "none" {
                                        view! {
                                            <div class="group-by-controls">
                                                <span class="group-label">"Group By:"</span>
                                                <div class="group-by-tags">
                                                    {group_by_labels.get().into_iter().map(|label| {
                                                        let label_clone = label.clone();
                                                        let label_display = label.clone();
                                                        view! {
                                                            <div class="group-by-tag">
                                                                {label_display}
                                                                <button
                                                                    class="tag-remove"
                                                                    on:click=move |_| remove_group_by(label_clone.clone())
                                                                >
                                                                    "x"
                                                                </button>
                                                            </div>
                                                        }
                                                    }).collect::<Vec<_>>()}
                                                    <input
                                                        type="text"
                                                        aria-label="Group by label" placeholder="label"
                                                        class="group-by-input"
                                                        id="group-by-input"
                                                        on:keydown=move |ev| {
                                                            if ev.key() == "Enter" {
                                                                if let Some(window) = web_sys::window() {
                                                                    if let Some(document) = window.document() {
                                                                        if let Some(element) = document.get_element_by_id("group-by-input") {
                                                                            if let Ok(input) = element.dyn_into::<web_sys::HtmlInputElement>() {
                                                                                let value = input.value();
                                                                                if !value.is_empty() {
                                                                                    add_group_by(value);
                                                                                    input.set_value("");
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    />
                                                </div>
                                            </div>
                                        }.into_view()
                                    } else {
                                        view! { <div></div> }.into_view()
                                    }}
                                </div>
                            </div>

                            <div class="generated-query">
                                <span class="group-label">"Generated PromQL Query:"</span>
                                <div class="query-preview">
                                    <code>{move || build_promql_query()}</code>
                                </div>
                            </div>
                        </div>
                    }.into_view()
                } else {
                    view! {
                        <div class="raw-query-editor">
                            <label for="metrics-explorer-promql-query">"PromQL Query:"</label>
                            <textarea id="metrics-explorer-promql-query"
                                prop:value=current_query
                                on:input=move |ev| set_current_query.set(event_target_value(&ev))
                                placeholder="Enter your PromQL query here..."
                                rows=6
                                class="query-textarea"
                            ></textarea>
                            <div class="query-help">
                                <span>"Examples: "</span>
                                <button class="query-example" on:click=move |_| set_current_query.set("horcrux_node_load1".to_string())>"horcrux_node_load1"</button>
                                <button class="query-example" on:click=move |_| set_current_query.set("avg(horcrux_node_cpu_usage_percent)".to_string())>"avg(horcrux_node_cpu_usage_percent)"</button>
                                <button class="query-example" on:click=move |_| set_current_query.set("max(horcrux_vm_cpu_usage_percent) by (name)".to_string())>"max(horcrux_vm_cpu_usage_percent) by (name)"</button>
                            </div>
                        </div>
                    }.into_view()
                }}
            </div>

            // Query Results
            {move || if !query_results.get().is_empty() || loading.get() {
                view! {
                    <div class="query-results">
                        <div class="results-header">
                            <h3>"Query Results"</h3>
                            <div class="results-controls">
                                <label for="metrics-explorer-chart-type">"Chart Type:"</label>
                                <select id="metrics-explorer-chart-type"
                                    prop:value=chart_type
                                    on:change=move |ev| set_chart_type.set(event_target_value(&ev))
                                >
                                    <option value="line">"Line Chart"</option>
                                    <option value="area">"Area Chart"</option>
                                    <option value="bar">"Bar Chart"</option>
                                    <option value="table">"Table"</option>
                                </select>
                                <label class="checkbox-label">
                                    <input
                                        type="checkbox"
                                        prop:checked=show_raw_data
                                        on:input=move |ev| set_show_raw_data.set(event_target_checked(&ev))
                                    />
                                    " Show Raw Data"
                                </label>
                            </div>
                        </div>

                        {move || if loading.get() {
                            view! { <div class="loading">"Executing query..."</div> }.into_view()
                        } else if query_results.get().is_empty() {
                            view! { <div class="no-data">"No data returned"</div> }.into_view()
                        } else {
                            let results = query_results.get();
                            let results_for_table = results.clone();
                            let results_for_chart = results.clone();
                            let results_for_summary = results.clone();
                            view! {
                                <div class="results-content">
                                    {move || if chart_type.get() == "table" || show_raw_data.get() {
                                        let table_data = results_for_table.clone();
                                        view! {
                                            <div class="results-table">
                                                <table class="data-table">
                                                    <thead>
                                                        <tr>
                                                            <th>"Timestamp"</th>
                                                            <th>"Value"</th>
                                                            <th>"Labels"</th>
                                                        </tr>
                                                    </thead>
                                                    <tbody>
                                                        {table_data.iter().flat_map(|result| &result.values).cloned().collect::<Vec<_>>().into_iter().map(|point| {
                                                            let timestamp = point.timestamp.format("%Y-%m-%d %H:%M:%S").to_string();
                                                            let value_formatted = format!("{:.4}", point.value);
                                                            let labels = point.labels.clone();
                                                            view! {
                                                                <tr>
                                                                    <td>{timestamp}</td>
                                                                    <td class="value-cell">{value_formatted}</td>
                                                                    <td class="labels-cell">
                                                                        {labels.into_iter().map(|(key, value)| {
                                                                            let k = key.clone();
                                                                            let v = value.clone();
                                                                            view! {
                                                                                <span class="label-pair">{k}"="{v}</span>
                                                                            }
                                                                        }).collect::<Vec<_>>()}
                                                                    </td>
                                                                </tr>
                                                            }
                                                        }).collect::<Vec<_>>()}
                                                    </tbody>
                                                </table>
                                            </div>
                                        }.into_view()
                                    } else {
                                        let chart_data = results_for_chart.clone();
                                        let svg = render_chart_svg(&chart_data, &chart_type.get());
                                        view! {
                                            <div class="chart-container">
                                                <div class="metrics-chart" id="metrics-chart" inner_html=svg></div>
                                            </div>
                                        }.into_view()
                                    }}

                                    <div class="results-summary">
                                        <div class="summary-stats">
                                            <span class="stat">"Series: "{results_for_summary.len()}</span>
                                            <span class="stat">"Data Points: "{results_for_summary.iter().map(|r| r.values.len()).sum::<usize>()}</span>
                                            <span class="stat">"Query: "{current_query.get()}</span>
                                        </div>
                                    </div>
                                </div>
                            }.into_view()
                        }}
                    </div>
                }.into_view()
            } else {
                view! {
                    <div class="empty-results">
                        <div class="empty-icon">"📊"</div>
                        <h3>"Ready to explore metrics"</h3>
                        <p>"Build a query using the query builder or write raw PromQL to get started"</p>
                    </div>
                }.into_view()
            }}
        </div>
    }
}

/// Inline SVG chart of query results: one polyline (line/area) or bar set per
/// label set, time on X, value on Y, with min/max/first/last axis labels.
pub(crate) fn render_chart_svg(results: &[MetricResult], chart_type: &str) -> String {
    use std::collections::BTreeMap;
    const W: f64 = 800.0;
    const H: f64 = 260.0;
    const PAD_L: f64 = 70.0;
    const PAD_B: f64 = 30.0;
    const COLORS: [&str; 6] = [
        "#2563eb", "#dc2626", "#16a34a", "#d97706", "#7c3aed", "#0891b2",
    ];

    let mut series: BTreeMap<String, Vec<(i64, f64)>> = BTreeMap::new();
    for r in results {
        for p in &r.values {
            let mut key: Vec<String> = p
                .labels
                .iter()
                .map(|(k, v)| format!("{}={}", k, v))
                .collect();
            key.sort();
            series
                .entry(key.join(", "))
                .or_default()
                .push((p.timestamp.timestamp(), p.value));
        }
    }
    let points: Vec<(i64, f64)> = series.values().flatten().cloned().collect();
    if points.is_empty() {
        return "<p>No data points in this range</p>".to_string();
    }
    let (t0, t1) = points.iter().fold((i64::MAX, i64::MIN), |(a, b), (t, _)| {
        (a.min(*t), b.max(*t))
    });
    let (mut v0, mut v1) = points.iter().fold((f64::MAX, f64::MIN), |(a, b), (_, v)| {
        (a.min(*v), b.max(*v))
    });
    if chart_type == "bar" || chart_type == "area" {
        v0 = v0.min(0.0);
    }
    if (v1 - v0).abs() < f64::EPSILON {
        v1 = v0 + 1.0;
    }
    let span = (t1 - t0).max(1) as f64;
    let x = |t: i64| PAD_L + (t - t0) as f64 / span * (W - PAD_L - 10.0);
    let y = |v: f64| 10.0 + (1.0 - (v - v0) / (v1 - v0)) * (H - PAD_B - 10.0);
    let fmt_t = |t: i64| {
        chrono::DateTime::from_timestamp(t, 0)
            .map(|d| d.format("%H:%M:%S").to_string())
            .unwrap_or_default()
    };
    let mut svg = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 {W} {H}' width='100%' role='img' class='metrics-svg'>\
         <line x1='{PAD_L}' y1='{b}' x2='{W}' y2='{b}' stroke='#9ca3af'/>\
         <line x1='{PAD_L}' y1='10' x2='{PAD_L}' y2='{b}' stroke='#9ca3af'/>\
         <text x='{lx}' y='16' font-size='11' text-anchor='end'>{v1:.2}</text>\
         <text x='{lx}' y='{b}' font-size='11' text-anchor='end'>{v0:.2}</text>\
         <text x='{PAD_L}' y='{tb}' font-size='11'>{ft0}</text>\
         <text x='{W}' y='{tb}' font-size='11' text-anchor='end'>{ft1}</text>",
        b = H - PAD_B,
        lx = PAD_L - 6.0,
        tb = H - 10.0,
        ft0 = fmt_t(t0),
        ft1 = fmt_t(t1),
    );
    let n = series.len().max(1) as f64;
    for (i, (name, pts)) in series.iter().enumerate() {
        let color = COLORS[i % COLORS.len()];
        let mut pts = pts.clone();
        pts.sort_by_key(|p| p.0);
        let name = name
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('\'', "&#39;");
        if chart_type == "bar" {
            let bw = ((W - PAD_L) / (pts.len().max(1) as f64 * n)).clamp(1.0, 20.0);
            for (t, v) in &pts {
                let x0 = x(*t) + i as f64 * bw;
                svg.push_str(&format!(
                    "<rect class='series' data-series='{name}' x='{x0:.1}' y='{:.1}' width='{bw:.1}' height='{:.1}' fill='{color}'><title>{name} {v}</title></rect>",
                    y(*v),
                    (y(v0) - y(*v)).max(0.0)
                ));
            }
        } else {
            let line: Vec<String> = pts
                .iter()
                .map(|(t, v)| format!("{:.1},{:.1}", x(*t), y(*v)))
                .collect();
            if chart_type == "area" {
                let first = pts.first().map(|p| x(p.0)).unwrap_or(PAD_L);
                let last = pts.last().map(|p| x(p.0)).unwrap_or(PAD_L);
                svg.push_str(&format!(
                    "<polygon points='{first:.1},{b:.1} {} {last:.1},{b:.1}' fill='{color}' fill-opacity='0.2'/>",
                    line.join(" "),
                    b = y(v0)
                ));
            }
            svg.push_str(&format!(
                "<polyline class='series' data-series='{name}' data-points='{}' points='{}' fill='none' stroke='{color}' stroke-width='2'><title>{name}</title></polyline>",
                pts.len(),
                line.join(" ")
            ));
            // Sample markers (a lone sample has no line segment to show).
            if pts.len() <= 120 {
                for (t, v) in &pts {
                    svg.push_str(&format!(
                        "<circle cx='{:.1}' cy='{:.1}' r='3' fill='{color}'><title>{v}</title></circle>",
                        x(*t),
                        y(*v)
                    ));
                }
            }
        }
        svg.push_str(&format!(
            "<text x='{:.1}' y='{:.1}' font-size='11' fill='{color}'>{}</text>",
            PAD_L + 6.0,
            24.0 + i as f64 * 14.0,
            if name.is_empty() {
                "value".to_string()
            } else {
                name.clone()
            }
        ));
    }
    svg.push_str("</svg>");
    svg
}
