//! Step 6 · Process: clean the detections with the project's rules and show what
//! each rule removed and the most detected species (port of `ProcessLive.svelte`
//! and `ProcessResults.svelte`).

use crate::components::{Button, Card, PageHeader, StatTile};
use crate::i18n::{t, tv};
use crate::project::{text, thousands};
use crate::state::{load_process_results, refresh_now, run_process, Store};
use crate::tauri;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::Value;

/// pamflow's rule names in plain words (falls back to pamflow's own text).
fn rule_label(rule: &str) -> String {
    let key = format!("process.rules.{rule}");
    let label = t(&key);
    if label == key { rule.to_string() } else { label }
}

fn int(v: &Value) -> i64 {
    v.as_i64().or_else(|| v.as_f64().map(|x| x as i64)).unwrap_or(0)
}

/// A bar `percent` wide in the given colour.
fn bar(percent: f64, fill: &str, height: u32) -> impl IntoView {
    view! {
        <div class="bar" role="progressbar" style=format!("height: {height}px")>
            <div class="fill" style=format!("width: {}%; background: {fill}", percent.clamp(0.0, 100.0))></div>
        </div>
    }
}

fn results(s: Value) -> impl IntoView {
    let raw = int(&s["raw"]);
    let steps: Vec<Value> = s["steps"].as_array().cloned().unwrap_or_default();
    let is_merge = |rule: &str| rule.starts_with("merged");
    // one row per rule that removed something, with what was left afterwards
    let funnel: Vec<_> = steps
        .iter()
        .filter_map(|st| {
            let rule = text(&st["rule"]);
            let (before, removed) = (int(&st["n_before"]), int(&st["n_removed"]));
            (removed > 0 || is_merge(&rule)).then(|| {
                let merge = is_merge(&rule);
                let left = before - removed;
                let label = if merge { t("process.mergedInto") } else { rule_label(&rule) };
                let pct = if raw > 0 { left as f64 / raw as f64 * 100.0 } else { 0.0 };
                let fill = if merge { "var(--sage-ink)" } else { "var(--peach-ink)" };
                view! {
                    <div class="funnel-row">
                        <div class="between">
                            <span>{label}</span>
                            <span>
                                {(removed > 0).then(|| view! { <span class="minus">{format!("−{}", thousands(removed))}</span>" " })}
                                <b>{thousands(left)}</b>
                            </span>
                        </div>
                        {bar(pct, fill, 12)}
                    </div>
                }
            })
        })
        .collect();
    let untouched: Vec<String> = steps
        .iter()
        .map(|st| text(&st["rule"]))
        .zip(steps.iter().map(|st| int(&st["n_removed"])))
        .filter(|(r, n)| *n == 0 && !is_merge(r))
        .map(|(r, _)| rule_label(&r))
        .collect();
    let species: Vec<Value> = s["species"].as_array().cloned().unwrap_or_default();
    let max_events = species.iter().map(|sp| int(&sp["events"])).max().unwrap_or(1).max(1);
    let n_species = int(&s["n_species"]);
    let species_rows: Vec<_> = species
        .iter()
        .map(|sp| {
            let events = int(&sp["events"]);
            view! {
                <div class="species-row">
                    <div class="names">
                        <span>{text(&sp["common_name"])}</span>
                        <i>{text(&sp["scientific_name"])}</i>
                    </div>
                    {bar(events as f64 / max_events as f64 * 100.0, "var(--accent-ink)", 10)}
                    <b>{events}</b>
                </div>
            }
        })
        .collect();
    let has_species = !species_rows.is_empty();
    view! {
        <div class="grid-4">
            <StatTile value=thousands(raw) label=t("process.raw") palette="lavender" />
            <StatTile value=thousands(int(&s["removed"])) label=t("process.removed") palette="peach" />
            <StatTile value=thousands(int(&s["events"])) label=t("process.events") palette="sage" />
            <StatTile value=n_species.to_string() label=t("process.species") palette="sky" />
        </div>
        <div class="grid-2 process-results">
            <Card title=t("process.funnelTitle") hint=t("process.funnelHint")>
                <div class="funnel-row">
                    <div class="between"><span>{t("process.allDetections")}</span><b>{thousands(raw)}</b></div>
                    {bar(100.0, "var(--lavender-ink)", 12)}
                </div>
                {funnel}
                {(!untouched.is_empty()).then(|| view! { <p class="muted">{t("process.untouched")}" "{untouched.join(" · ")}</p> })}
            </Card>
            <Card title=t("process.speciesTitle") hint=tv("process.speciesHint", &[("n", n_species.to_string())])>
                {if has_species {
                    species_rows.into_any()
                } else {
                    view! { <p class="muted">{t("process.noEvents")}</p> }.into_any()
                }}
            </Card>
        </div>
    }
}

#[component]
pub fn ProcessScreen(store: Store) -> impl IntoView {
    if !store.folder.get_untracked().is_empty() {
        if store.facts.get_untracked().is_none() && !store.checking.get_untracked() {
            spawn_local(async move { refresh_now(store).await });
        }
        if store.process_summary.get_untracked().is_none() {
            load_process_results(store);
        }
    }
    let running = move || store.process_status.get() == "running";
    let summary = move || store.process_summary.get().filter(|s| s["available"].as_bool().unwrap_or(false));

    let rules = move || {
        let r = store.fact("processing");
        if r.is_null() {
            return ().into_any();
        }
        let min_conf = match r["thresholds_file"].as_str() {
            Some(f) if !f.is_empty() => tv("process.perSpecies", &[("file", f.to_string())]),
            _ if r["min_confidence"].is_null() => "–".to_string(),
            _ => text(&r["min_confidence"]),
        };
        let outside = if r["drop_outside_deployment"].as_bool().unwrap_or(true) { t("process.dropped") } else { t("process.kept") };
        let (nw, nb) = (int(&r["n_whitelist"]), int(&r["n_blacklist"]));
        let dates: Vec<String> = match &r["date_range"] {
            Value::Array(a) => a.iter().map(text).collect(),
            _ => Vec::new(),
        };
        let season = text(&r["season_file"]);
        view! {
            <dl>
                <dt>{t("process.minConfidence")}</dt><dd>{min_conf}</dd>
                <dt>{t("process.outsideDeployment")}</dt><dd>{outside}</dd>
                <dt>{t("process.mergeGap")}</dt><dd>{tv("process.seconds", &[("n", text(&r["merge_gap_s"]))])}</dd>
                {(nw > 0).then(|| view! { <dt>{t("process.whitelist")}</dt><dd>{tv("process.nSpecies", &[("n", nw.to_string())])}</dd> })}
                {(nb > 0).then(|| view! { <dt>{t("process.blacklist")}</dt><dd>{tv("process.nSpecies", &[("n", nb.to_string())])}</dd> })}
                {(dates.len() == 2).then(|| view! { <dt>{t("process.dates")}</dt><dd>{dates.join(" – ")}</dd> })}
                {(!season.is_empty()).then(|| view! { <dt>{t("process.seasons")}</dt><dd>{season}</dd> })}
            </dl>
        }
        .into_any()
    };

    let body = move || {
        if store.folder.get().is_empty() {
            return view! {
                <Card title=t("detect.chooseProject")>
                    <div><Button variant="primary" on_click=move |_| store.screen.set("project")>{t("detect.goProject")}</Button></div>
                </Card>
            }
            .into_any();
        }
        let run_label = move || {
            if running() {
                t("process.running")
            } else if summary().is_some() {
                t("process.runAgain")
            } else {
                t("process.run")
            }
        };
        view! {
            <Card title=t("process.rulesTitle") hint=t("process.rulesHint")>
                {rules}
                <div class="actions">
                    <Button variant="primary" size="lg" disabled=Signal::derive(running) on_click=move |_| run_process(store)>
                        {run_label}
                    </Button>
                    {move || summary().map(|s| {
                        let dir = text(&s["out_dir"]);
                        view! {
                            <Button on_click=move |_| { let d = dir.clone(); spawn_local(async move { tauri::show_folder(&d).await }) }>
                                {t("detect.openFolder")}
                            </Button>
                            <span class="muted">{tv("process.updated", &[("when", text(&s["updated"]))])}</span>
                        }
                    })}
                </div>
                {move || (store.process_status.get() == "failed").then(|| {
                    let log = store.process_log.get();
                    let tail = log[log.len().saturating_sub(15)..].join("\n");
                    view! {
                        <p class="problem">{store.process_message.get()}</p>
                        {(!tail.is_empty()).then(|| view! { <pre class="log">{tail}</pre> })}
                    }
                })}
            </Card>
            {move || match summary() {
                Some(s) => results(s).into_any(),
                None if store.process_status.get() == "done"
                    || store.process_summary.get().is_some_and(|s| s["available"] == Value::Bool(false)) =>
                {
                    view! { <Card title=t("process.noResultsTitle") hint=t("process.noResultsHint")>{()}</Card> }.into_any()
                }
                None => ().into_any(),
            }}
        }
        .into_any()
    };

    view! {
        <PageHeader number=6 name=t("stages.process") title=t("process.title") intro=t("process.intro") />
        {body}
    }
}
