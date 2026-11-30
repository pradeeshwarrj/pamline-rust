//! Step 5 · Detect: BirdNET on the recordings (port of `DetectLive.svelte`).
//! The run uses the live job panel (progress, Stop, Continue, finished files).

use crate::components::{Badge, Button, Card, PageHeader, Pills};
use crate::i18n::{t, tv};
use crate::longjob::{is_active, LongJobPanel};
use crate::project::text;
use crate::state::{refresh_now, start_detect, Store};
use leptos::prelude::*;
use leptos::task::spawn_local;

/// "Test on N" runs BirdNET on this many files.
const TEST_FILES: i64 = 5;

#[component]
pub fn DetectScreen(store: Store) -> impl IntoView {
    if !store.folder.get_untracked().is_empty() && store.facts.get_untracked().is_none() && !store.checking.get_untracked() {
        spawn_local(async move { refresh_now(store).await });
    }
    let physical = move || store.fact("cores_physical").as_i64().unwrap_or(4).max(1);
    let logical = move || store.fact("cores_logical").as_i64().unwrap_or_else(physical);
    // a few common sizes up to "all but two" physical cores
    let choices = move || {
        let (p, l) = (physical(), logical());
        let mut c: Vec<i64> =
            [2, 4, 8, 12, (p - 2).max(1)].into_iter().filter(|n| *n >= 1 && *n <= (p - 1).max(1) && *n <= l).collect();
        c.sort();
        c.dedup();
        c
    };
    let workers = RwSignal::new(0i64);
    Effect::new(move |_| {
        if workers.get_untracked() == 0 && store.facts.get().is_some() {
            let want = store.fact("workers").as_i64().unwrap_or((physical() / 2).max(1));
            if let Some(best) = choices().into_iter().min_by_key(|n| (n - want).abs()) {
                workers.set(best);
            }
        }
    });
    let scope = RwSignal::new("test".to_string());

    let job = store.detect_job;
    let active = move || is_active(job.status.get());
    let busy_elsewhere = move || is_active(store.filter_job.status.get()) || is_active(store.std_job.status.get());
    let can_start = move || !store.folder.get().is_empty() && !active() && !busy_elsewhere();
    let start_label = move || {
        if job.status.get() == "stopped" || job.already_done.get() > 0 { t("detect.continue") } else { t("detect.start") }
    };
    let start = move |_| {
        let n = if scope.get_untracked() == "test" { Some(TEST_FILES) } else { None };
        start_detect(store, workers.get_untracked(), n);
    };

    let settings_card = move || {
        if active() {
            return ().into_any();
        }
        let options: Vec<(String, String)> = choices().into_iter().map(|n| (n.to_string(), n.to_string())).collect();
        let scopes = vec![("test".to_string(), tv("detect.testFew", &[("n", TEST_FILES.to_string())])), ("all".to_string(), t("detect.allFiles"))];
        let model_missing = store.facts.get().is_some() && !store.fact("model_found").as_bool().unwrap_or(false);
        view! {
            <Card title=t("detect.settings") hint=t("detect.settingsHint")>
                <div class="grid-2">
                    <div class="field">
                        <span class="label">{t("project.workers")}</span>
                        <Pills options=options value=Signal::derive(move || workers.get().to_string())
                            on_change=move |v: String| workers.set(v.parse().unwrap_or(2)) />
                        <span class="muted">{tv("project.workersHint", &[("n", physical().to_string())])}</span>
                    </div>
                    <div class="field">
                        <span class="label">{t("detect.files")}</span>
                        <Pills options=scopes value=Signal::derive(move || scope.get()) on_change=move |v: String| scope.set(v) />
                    </div>
                </div>
                <div class="actions">
                    <Button variant="primary" size="lg" disabled=Signal::derive(move || !can_start()) on_click=start>
                        "▶ "{start_label}
                    </Button>
                    {move || busy_elsewhere().then(|| view! { <Badge palette="peach">{t("standardize.busy")}</Badge> })}
                    {model_missing.then(|| view! {
                        <Badge palette="peach">{tv("project.modelMissing", &[("file", text(&store.fact("model_file")))])}</Badge>
                    })}
                </div>
            </Card>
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
        view! {
            {settings_card}
            {move || (job.status.get() != "idle").then(|| view! { <LongJobPanel job=job kind="detect" /> })}
        }
        .into_any()
    };

    let intro = move || {
        let root = text(&store.fact("root"));
        let grid = root.rsplit(['/', '\\']).next().unwrap_or("").to_string();
        if root.is_empty() { String::new() } else { tv("detect.intro", &[("grid", grid)]) }
    };
    view! {
        {move || view! { <PageHeader number=5 name=t("stages.detect") title=t("detect.title") intro=intro() /> }}
        {body}
    }
}
