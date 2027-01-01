use crate::{analysis, model::*, project_context, readiness};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub id: i64,
    pub at: i64,
    pub scope: String,
    pub schema: u32,
    pub cancelled: bool,
    pub refreshed: Vec<String>,
    pub resources: BTreeMap<String, Option<u64>>,
    pub groups: BTreeMap<String, Option<u64>>,
}
#[derive(Clone, Debug)]
pub struct Point {
    pub at: i64,
    pub value: Option<u64>,
    pub reason: String,
}
#[derive(Clone, Debug)]
pub struct Recommendation {
    pub key: String,
    pub resource: Option<String>,
    pub group: Option<String>,
    pub level: Readiness,
    pub title: String,
    pub evidence: Vec<String>,
    pub amount: u64,
}

pub fn group_volume(report: &ScanReport, group: &ProjectGroup) -> (u64, bool) {
    let resources: Vec<_> = report
        .resources
        .iter()
        .filter(|r| r.owners.iter().any(|o| group.members.contains(o)))
        .collect();
    let size = resources.iter().map(|r| r.measurement.logical_bytes).sum();
    let complete = report.refreshed_resources.is_empty()
        && !report.cancelled
        && resources
            .iter()
            .all(|r| r.measurement.measured && r.measurement.complete);
    (size, complete)
}
impl Snapshot {
    pub fn from_report(id: i64, report: &ScanReport) -> Self {
        Self {
            id,
            at: report.finished,
            scope: report.scope.clone(),
            schema: report.schema,
            cancelled: report.cancelled,
            refreshed: report.refreshed_resources.clone(),
            resources: report
                .resources
                .iter()
                .map(|r| {
                    (
                        r.id.clone(),
                        (r.measurement.measured && r.measurement.complete)
                            .then_some(r.measurement.logical_bytes),
                    )
                })
                .collect(),
            groups: report
                .analysis
                .groups
                .iter()
                .map(|g| {
                    let (bytes, complete) = group_volume(report, g);
                    (g.id.clone(), complete.then_some(bytes))
                })
                .collect(),
        }
    }
}

pub fn series(
    history: &[Snapshot],
    current: &ScanReport,
    upper_id: Option<i64>,
    id: &str,
    group: bool,
    days: u32,
) -> Vec<Point> {
    let cutoff = current.finished.saturating_sub(days as i64 * 86400);
    let mut points = vec![];
    for snapshot in history
        .iter()
        .filter(|s| {
            upper_id.is_none_or(|i| s.id <= i) && s.at >= cutoff && s.at <= current.finished
        })
        .rev()
    {
        if !group && !snapshot.refreshed.is_empty() && !snapshot.refreshed.iter().any(|x| x == id) {
            continue;
        }
        let compatible = snapshot.scope == current.scope
            && snapshot.schema == current.schema
            && !snapshot.cancelled;
        let value = if compatible {
            if group {
                snapshot.groups.get(id).copied().flatten()
            } else {
                snapshot.resources.get(id).copied().flatten()
            }
        } else {
            None
        };
        let reason = if snapshot.cancelled {
            "Отмена"
        } else if !compatible {
            "Другая область / версия правил"
        } else if value.is_none() {
            "Нет полного сопоставимого замера"
        } else {
            "Полный замер"
        };
        points.push(Point {
            at: snapshot.at,
            value,
            reason: reason.into(),
        });
    }
    let leading = points
        .iter()
        .position(|p| p.value.is_some())
        .unwrap_or(points.len());
    points.drain(..leading);
    points
}

pub fn selected_classes(resource: &Resource) -> BTreeSet<String> {
    resource
        .measurement
        .parts
        .iter()
        .filter(|p| {
            p.class == analysis::INTERMEDIATE
                || p.class == analysis::INCREMENTAL
                || (resource.kind == ResourceKind::Bytecode && p.class == analysis::OTHER)
        })
        .map(|p| p.class.clone())
        .collect()
}

pub fn recommendations(
    report: &ScanReport,
    settings: &Settings,
    history: &[Snapshot],
    upper_id: Option<i64>,
) -> Vec<Recommendation> {
    if report.finished == 0 || report.cancelled {
        return vec![];
    }
    let mut items = vec![];
    for group in &report.analysis.groups {
        let (size, complete) = group_volume(report, group);
        if complete
            && settings
                .project_budgets
                .get(&group.id)
                .is_some_and(|b| *b > 0 && size > *b)
        {
            items.push(Recommendation { key: format!("budget:group:{}",group.id), resource: None, group: Some(group.id.clone()), level: Readiness::Review, title: format!("{} превысил бюджет проекта",group.name), evidence: vec![format!("{} / {}. Общие package caches не распределяются между проектами и не входят в этот бюджет.",bytes(size),bytes(settings.project_budgets[&group.id]))], amount: size });
        }
    }
    for resource in &report.resources {
        let classes = selected_classes(resource);
        let assessment = readiness::evaluate(report, resource, settings, Some(&classes));
        let amount = resource
            .measurement
            .parts
            .iter()
            .filter(|p| classes.contains(&p.class))
            .map(|p| p.bytes)
            .sum::<u64>();
        let mut reasons = assessment.reasons;
        let points = series(
            history,
            report,
            upper_id,
            &resource.id,
            false,
            settings.trend_days,
        );
        let last = points.last().and_then(|p| p.value);
        let previous = points.iter().rev().skip(1).find_map(|p| p.value);
        let growing = last.zip(previous).filter(|(a, b)| {
            a > b && a - b >= settings.growth_alert_mib.saturating_mul(1024 * 1024)
        });
        let budget = settings.resource_budgets.get(&resource.id).filter(|b| {
            **b > 0 && resource.measurement.complete && resource.measurement.logical_bytes > **b
        });
        let groups: BTreeSet<_> = report
            .analysis
            .groups
            .iter()
            .filter(|g| {
                resource
                    .owners
                    .iter()
                    .chain(&resource.potential_consumers)
                    .any(|p| g.members.contains(p))
            })
            .map(|g| &g.id)
            .collect();
        let unknown = resource.owners.is_empty() && resource.potential_consumers.is_empty();
        let old_owner = resource
            .owners
            .iter()
            .filter_map(|id| report.projects.iter().find(|p| &p.id == id))
            .find(|p| {
                p.source.complete
                    && p.source.last_modified.max(p.git_activity).is_some_and(|t| {
                        report.finished.saturating_sub(t) >= settings.inactive_days as i64 * 86400
                    })
            });
        let (code, title) = if let Some((a, b)) = growing {
            reasons.insert(
                0,
                format!(
                    "За последний сопоставимый интервал: {} → {}, прирост {}",
                    bytes(b),
                    bytes(a),
                    bytes(a - b)
                ),
            );
            ("growth", format!("Быстро растёт: {}", resource.name))
        } else if let Some(limit) = budget {
            reasons.insert(
                0,
                format!(
                    "Лимит {} превышен: {}",
                    bytes(*limit),
                    bytes(resource.measurement.logical_bytes)
                ),
            );
            ("budget", format!("Превышен бюджет: {}", resource.name))
        } else if unknown {
            reasons.insert(
                0,
                "Нет подтверждённого владельца/потребителя; можно уточнить связь вручную".into(),
            );
            ("unowned", format!("Владелец неизвестен: {}", resource.name))
        } else if groups.len() > 1 {
            reasons.insert(
                0,
                format!(
                    "Связан с {} логическими проектами. Полный круг потребителей неизвестен.",
                    groups.len()
                ),
            );
            ("shared", format!("Общий ресурс: {}", resource.name))
        } else if let Some(project) = old_owner {
            reasons.insert(0,format!("{}: нет наблюдаемых изменений более {} дней; время фактического использования не проверено",project.name,settings.inactive_days));
            (
                "old",
                format!("Давние изменения исходников: {}", resource.name),
            )
        } else if amount > 0 {
            ("parts", format!("Промежуточные данные: {}", resource.name))
        } else {
            continue;
        };
        items.push(Recommendation {
            key: format!("{code}:resource:{}", resource.id),
            resource: Some(resource.id.clone()),
            group: None,
            level: assessment.level,
            title,
            evidence: reasons,
            amount: if amount > 0 {
                amount
            } else {
                resource.measurement.logical_bytes
            },
        });
    }
    items.sort_by_key(|r| {
        (
            if r.key.starts_with("growth:") || r.key.starts_with("budget:") {
                0
            } else {
                1
            },
            std::cmp::Reverse(r.amount),
        )
    });
    items
}

pub fn signal_visible(settings: &Settings, item: &Recommendation) -> bool {
    settings.alerts_paused_until <= now() && !settings.muted_signals.contains(&item.key)
}

pub fn group_for_project<'a>(report: &'a ScanReport, id: &str) -> Option<&'a ProjectGroup> {
    report
        .analysis
        .groups
        .iter()
        .find(|g| g.members.iter().any(|m| m == id))
}

pub fn context_counts(report: &ScanReport, settings: &Settings) -> (usize, usize) {
    report.projects.iter().fold((0, 0), |(main, aux), p| {
        if project_context::role(report, settings, &p.id).auxiliary() {
            (main, aux + 1)
        } else {
            (main + 1, aux)
        }
    })
}
