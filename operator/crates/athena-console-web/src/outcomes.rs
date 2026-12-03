//! Outcomes: what the fleet's experiments came to, as three panel-kit content
//! kinds read straight from the cluster snapshot.
//!
//! - funnel: created -> finished -> succeeded -> scored -> kept;
//! - forest: the objective most templates share, one estimate per template
//!   (mean and 95% interval over its scored experiments) against the mean of
//!   every scored run of that objective;
//! - histogram: experiment runtime in minutes.
//!
//! Objectives with different names are never put on one axis: their scales
//! are unrelated.

use std::collections::BTreeMap;

use dioxus::prelude::*;
use panel_kit_core::widgets::forest::{Estimate, ForestModel};
use panel_kit_core::widgets::funnel::{Funnel, FunnelStage};
use panel_kit_core::widgets::histogram::HistogramModel;
use panel_kit_core::widgets::ContentView;

use crate::models::ResourceSummary;

/// z for a two-sided 95% normal interval.
const Z95: f64 = 1.96;

/// created -> finished -> succeeded -> scored -> kept.
pub fn lifecycle(experiments: &[ResourceSummary]) -> Vec<FunnelStage> {
    let count = |keep: &dyn Fn(&ResourceSummary) -> bool| {
        experiments.iter().filter(|e| keep(e)).count() as u64
    };
    let succeeded = |e: &ResourceSummary| e.phase == "Succeeded";
    let scored = |e: &ResourceSummary| succeeded(e) && e.objective_value.is_some_and(f64::is_finite);
    vec![
        FunnelStage::new("created", experiments.len() as u64),
        FunnelStage {
            label: "finished".into(),
            count: count(&|e| matches!(e.phase.as_str(), "Succeeded" | "Failed")),
        },
        FunnelStage { label: "succeeded".into(), count: count(&succeeded) },
        FunnelStage { label: "scored".into(), count: count(&scored) },
        FunnelStage {
            label: "kept".into(),
            count: count(&|e| scored(e) && e.decision.as_deref() == Some("Keep")),
        },
    ]
}

/// The objective shared by the most templates (ties: more scored runs, then
/// name), with one estimate per template. `None` when nothing is scored.
pub fn objective_by_template(experiments: &[ResourceSummary]) -> Option<(String, ForestModel)> {
    // objective -> template -> values
    let mut by: BTreeMap<&str, BTreeMap<&str, Vec<f64>>> = BTreeMap::new();
    for e in experiments {
        let (Some(objective), Some(value)) = (e.objective.as_deref(), e.objective_value) else {
            continue;
        };
        if e.phase != "Succeeded" || !value.is_finite() {
            continue;
        }
        let template = e.template.as_deref().unwrap_or("(no template)");
        by.entry(objective).or_default().entry(template).or_default().push(value);
    }
    let (objective, templates) = by.into_iter().max_by(|(a_name, a), (b_name, b)| {
        let runs = |t: &BTreeMap<&str, Vec<f64>>| t.values().map(Vec::len).sum::<usize>();
        (a.len(), runs(a))
            .cmp(&(b.len(), runs(b)))
            .then_with(|| b_name.cmp(a_name))
    })?;
    let all: Vec<f64> = templates.values().flatten().copied().collect();
    let reference = all.iter().sum::<f64>() / all.len() as f64;
    let estimates = templates
        .iter()
        .filter_map(|(template, values)| Estimate::from_samples(*template, values, Z95))
        .collect();
    Some((objective.to_owned(), ForestModel { estimates, reference: Some(reference) }))
}

/// Runtime of every experiment that reports one, in minutes.
pub fn runtime_minutes(experiments: &[ResourceSummary]) -> HistogramModel {
    HistogramModel {
        samples: experiments
            .iter()
            .filter_map(|e| e.runtime_seconds)
            .filter(|s| *s >= 0)
            .map(|s| s as f64 / 60.0)
            .collect(),
        bins: 12,
    }
}

/// The Outcomes panel body.
pub fn outcomes_view(experiments: &[ResourceSummary]) -> Element {
    let funnel = Funnel::new(&lifecycle(experiments));
    let forest = objective_by_template(experiments);
    let histogram = runtime_minutes(experiments).binned();
    let noop = EventHandler::new(|_| {});
    rsx! {
        div { class: "outcomes",
        div { class: "view-head",
            h2 { "Outcomes" }
            p { "What the fleet's experiments came to, read from Experiment status." }
        }
        div { class: "section-label", "Lifecycle" }
        {panel_kit::widgets::content_view(ContentView::Funnel(&funnel), 0, noop)}
        div { class: "section-label",
            match &forest {
                Some((objective, _)) => format!("Objective by template: {objective}"),
                None => "Objective by template".to_owned(),
            }
        }
        {
            let (unit, model) = forest.unwrap_or_else(|| ("objective".to_owned(), ForestModel::default()));
            let view = model.view();
            panel_kit::widgets::content_view(ContentView::Forest { forest: &view, unit: &unit }, 0, noop)
        }
        div { class: "section-label", "Runtime" }
        {panel_kit::widgets::content_view(ContentView::Histogram { histogram: &histogram, unit: "min" }, 0, noop)}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    /// (phase, template, objective, value, decision)
    type Exp = (&'static str, Option<&'static str>, Option<&'static str>, Option<f64>, Option<&'static str>);

    fn exps(rows: &[Exp]) -> Vec<ResourceSummary> {
        rows.iter()
            .map(|&(phase, template, objective, value, decision)| ResourceSummary {
                phase: phase.into(),
                template: template.map(Into::into),
                objective: objective.map(Into::into),
                objective_value: value,
                decision: decision.map(Into::into),
                ..Default::default()
            })
            .collect()
    }

    #[rstest]
    #[case::empty(&[], [0, 0, 0, 0, 0])]
    #[case::pending_is_not_finished(&[("Pending", None, None, None, None)], [1, 0, 0, 0, 0])]
    #[case::failed_finishes_but_never_succeeds(&[("Failed", None, Some("m"), Some(1.0), Some("Keep"))], [1, 1, 0, 0, 0])]
    #[case::unscored_success_stops_at_succeeded(&[("Succeeded", None, None, None, Some("Keep"))], [1, 1, 1, 0, 0])]
    #[case::nan_is_not_scored(&[("Succeeded", None, Some("m"), Some(f64::NAN), None)], [1, 1, 1, 0, 0])]
    #[case::kept_and_discarded(
        &[("Succeeded", None, Some("m"), Some(1.0), Some("Keep")), ("Succeeded", None, Some("m"), Some(2.0), Some("Discard"))],
        [2, 2, 2, 2, 1]
    )]
    fn lifecycle_counts_each_stage(#[case] rows: &[Exp], #[case] expected: [u64; 5]) {
        let counts: Vec<u64> = lifecycle(&exps(rows)).iter().map(|s| s.count).collect();
        assert_eq!(counts, expected);
    }

    #[rstest]
    #[case::nothing_scored(&[("Succeeded", Some("a"), None, None, None)], None)]
    #[case::failed_runs_ignored(&[("Failed", Some("a"), Some("m"), Some(1.0), None)], None)]
    #[case::most_templates_wins(
        &[("Succeeded", Some("a"), Some("loss"), Some(1.0), None), ("Succeeded", Some("a"), Some("loss"), Some(1.0), None),
          ("Succeeded", Some("a"), Some("loss"), Some(1.0), None),
          ("Succeeded", Some("b"), Some("score"), Some(1.0), None), ("Succeeded", Some("c"), Some("score"), Some(3.0), None)],
        Some(("score", vec!["b", "c"], 2.0))
    )]
    #[case::tie_on_templates_goes_to_more_runs(
        &[("Succeeded", Some("a"), Some("x"), Some(1.0), None),
          ("Succeeded", Some("a"), Some("y"), Some(4.0), None), ("Succeeded", Some("a"), Some("y"), Some(6.0), None)],
        Some(("y", vec!["a"], 5.0))
    )]
    #[case::missing_template_is_named(&[("Succeeded", None, Some("m"), Some(2.0), None)], Some(("m", vec!["(no template)"], 2.0)))]
    fn forest_picks_one_objective(
        #[case] rows: &[Exp],
        #[case] expected: Option<(&str, Vec<&str>, f64)>,
    ) {
        let got = objective_by_template(&exps(rows)).map(|(objective, model)| {
            let labels: Vec<String> = model.estimates.iter().map(|e| e.label.clone()).collect();
            (objective, labels, model.reference.unwrap())
        });
        let expected = expected.map(|(o, l, r)| (o.to_owned(), l.into_iter().map(String::from).collect::<Vec<_>>(), r));
        assert_eq!(got, expected);
    }

    #[rstest]
    #[case::none(&[], &[])]
    #[case::minutes(&[Some(60), Some(90)], &[1.0, 1.5])]
    #[case::missing_and_negative_dropped(&[None, Some(-5), Some(120)], &[2.0])]
    fn runtime_is_in_minutes(#[case] seconds: &[Option<i64>], #[case] minutes: &[f64]) {
        let rows: Vec<ResourceSummary> = seconds
            .iter()
            .map(|&runtime_seconds| ResourceSummary { runtime_seconds, ..Default::default() })
            .collect();
        assert_eq!(runtime_minutes(&rows).samples, minutes);
    }
}
