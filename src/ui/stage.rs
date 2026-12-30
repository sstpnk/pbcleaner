use super::*;

impl App {
    pub(super) fn overview_groups(&mut self, ui: &mut egui::Ui) {
        let mut groups: Vec<_> = self
            .report
            .analysis
            .groups
            .iter()
            .map(|g| {
                let size = self
                    .report
                    .resources
                    .iter()
                    .filter(|r| r.owners.iter().any(|o| g.members.contains(o)))
                    .map(|r| r.measurement.logical_bytes)
                    .sum::<u64>();
                (g.clone(), size)
            })
            .collect();
        groups.sort_by_key(|(_, size)| std::cmp::Reverse(*size));
        for (group, size) in groups.into_iter().filter(|(_, s)| *s > 0).take(6) {
            card(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.link(RichText::new(&group.name).strong()).clicked() {
                        self.selected_project = group.working_copies.first().cloned();
                        self.page = Page::Projects;
                    }
                    ui.strong(bytes(size));
                });
                ui.label(format!(
                    "{} пакетов · {} рабочих копий · каждый ресурс учтён в проекте один раз",
                    group.members.len(),
                    group.working_copies.len()
                ));
                if group
                    .members
                    .iter()
                    .any(|id| self.settings.protected.contains(id))
                {
                    ui.colored_label(accent(ui), "Есть защищённые рабочие копии / пакеты");
                }
            });
            ui.add_space(6.0);
        }
    }

    pub(super) fn disk_selector(&mut self, ui: &mut egui::Ui) {
        ui.heading("Диски для проверки");
        ui.label(
            RichText::new(
                "Проекты и известные хранилища ищутся по всей глубине. Настройка глубины не нужна.",
            )
            .color(muted(ui)),
        );
        let mut changed = false;
        ui.add_enabled_ui(!self.running, |ui| {
            for drive in platform::drives() {
                let normalized = platform::normalized(&drive.path);
                let mut selected = self
                    .settings
                    .roots
                    .iter()
                    .any(|r| platform::normalized(r) == normalized);
                let title = format!(
                    "{}  ·  свободно {} из {}{}",
                    drive.path.display(),
                    bytes(drive.free),
                    bytes(drive.total),
                    if drive.removable {
                        " · съёмный"
                    } else {
                        ""
                    }
                );
                if ui.checkbox(&mut selected, title).changed() {
                    self.settings
                        .roots
                        .retain(|r| platform::normalized(r) != normalized);
                    if selected {
                        self.settings.roots.push(drive.path);
                    }
                    changed = true;
                }
            }
        });
        if changed {
            self.persist();
        }
        ui.label(RichText::new("Каталоги без доступа, облачные placeholders и цели ссылок вне выбранных дисков перечисляются в отчёте. Настройки и история самого pbcleaner сохраняются локально.").small().color(muted(ui)));
    }

    pub(super) fn projects_tree(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text("Найти проект, пакет или путь")
                    .desired_width(230.0),
            );
            egui::ComboBox::from_id_salt("project-ecosystem")
                .selected_text(&self.ecosystem)
                .show_ui(ui, |ui| {
                    for e in ["Все", "Rust", "Node.js", "Python", "Gradle", "Git"] {
                        ui.selectable_value(&mut self.ecosystem, e.into(), e);
                    }
                });
            ui.checkbox(&mut self.with_resources, "С ресурсами");
            ui.checkbox(&mut self.protected_only, "Защищённые");
            ui.checkbox(&mut self.old_only, "Давно не менялись");
            ui.checkbox(&mut self.largest_first, "Сначала большие");
        });
        ui.label(
            RichText::new(format!(
                "{} проектов · {} пакетов/корней · {} связей",
                self.report.analysis.groups.len(),
                self.report.projects.len(),
                self.report.analysis.edges.len()
            ))
            .color(muted(ui)),
        );
        ui.add_space(10.0);
        let mut groups = self.report.analysis.groups.clone();
        if groups.is_empty() {
            groups = self
                .report
                .projects
                .iter()
                .map(|p| ProjectGroup {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    members: vec![p.id.clone()],
                    working_copies: vec![p.id.clone()],
                })
                .collect();
        }
        let group_size = |g: &ProjectGroup| {
            self.report
                .resources
                .iter()
                .filter(|r| r.owners.iter().any(|o| g.members.contains(o)))
                .map(|r| r.measurement.logical_bytes)
                .sum::<u64>()
        };
        if self.largest_first {
            groups.sort_by_key(|g| std::cmp::Reverse(group_size(g)));
        } else {
            groups.sort_by_key(|g| g.name.to_lowercase());
        }
        let query = self.query.to_lowercase();
        let expanded = groups.len() < 30;
        let mut visible = 0;
        egui::ScrollArea::vertical()
            .id_salt("project-tree")
            .show(ui, |ui| {
                for group in groups {
                    if self.with_resources
                        && !self.report.resources.iter().any(|r| {
                            r.owners
                                .iter()
                                .chain(&r.potential_consumers)
                                .any(|o| group.members.contains(o))
                        })
                    {
                        continue;
                    }
                    let members: Vec<Project> = self
                        .report
                        .projects
                        .iter()
                        .filter(|p| group.members.contains(&p.id))
                        .cloned()
                        .collect();
                    let matches: BTreeSet<String> = members
                        .iter()
                        .filter(|p| {
                            (query.is_empty()
                                || format!("{} {}", p.name, p.path.display())
                                    .to_lowercase()
                                    .contains(&query))
                                && (self.ecosystem == "Все"
                                    || p.ecosystems.contains(&self.ecosystem))
                                && (!self.protected_only
                                    || self.settings.protected.contains(&p.id)
                                    || group
                                        .working_copies
                                        .iter()
                                        .any(|id| self.settings.protected.contains(id)))
                                && (!self.old_only || is_old(p, self.settings.inactive_days))
                        })
                        .map(|p| p.id.clone())
                        .collect();
                    if matches.is_empty() {
                        continue;
                    }
                    visible += 1;
                    let size: u64 = self
                        .report
                        .resources
                        .iter()
                        .filter(|r| r.owners.iter().any(|o| group.members.contains(o)))
                        .map(|r| r.measurement.logical_bytes)
                        .sum();
                    egui::CollapsingHeader::new(format!(
                        "{}   ·   {}   ·   {} пакетов",
                        group.name,
                        bytes(size),
                        members.len()
                    ))
                    .id_salt((&group.id, !query.is_empty()))
                    .default_open(expanded || !query.is_empty())
                    .show(ui, |ui| {
                        let mut protected_group = group
                            .working_copies
                            .iter()
                            .all(|id| self.settings.protected.contains(id));
                        if ui
                            .checkbox(
                                &mut protected_group,
                                "Защитить весь проект (все рабочие копии)",
                            )
                            .changed()
                        {
                            for id in &group.working_copies {
                                if protected_group {
                                    self.settings.protected.insert(id.clone());
                                } else {
                                    self.settings.protected.remove(id);
                                }
                            }
                            self.persist();
                        }
                        if group.working_copies.len() > 1 {
                            ui.colored_label(
                                ACCENT,
                                format!(
                                    "{} рабочих копий одного Git-репозитория",
                                    group.working_copies.len()
                                ),
                            );
                        }
                        for root in &group.working_copies {
                            if let Some(project) = members.iter().find(|p| &p.id == root) {
                                self.project_row(
                                    ui,
                                    project,
                                    if project.git_common_dir.is_some() {
                                        "Рабочая копия Git"
                                    } else {
                                        "Корень workspace / проект без Git"
                                    },
                                );
                                ui.indent(("modules", root), |ui| {
                                    let mut children: Vec<_> = members
                                        .iter()
                                        .filter(|p| {
                                            p.id != *root
                                                && p.path.starts_with(&project.path)
                                                && matches.contains(&p.id)
                                        })
                                        .collect();
                                    children.sort_by_key(|p| p.path.clone());
                                    for child in children {
                                        let label = if child.workspace.is_some() {
                                            "Пакет workspace"
                                        } else {
                                            "Вложенный пакет"
                                        };
                                        self.project_row(ui, child, label);
                                    }
                                });
                            }
                        }
                    });
                    ui.add_space(6.0);
                }
                if visible == 0 {
                    empty(
                        ui,
                        "Проекты не найдены",
                        "Выберите диск и запустите сканирование или измените фильтры.",
                    );
                }
            });
    }

    fn project_row(&mut self, ui: &mut egui::Ui, project: &Project, role: &str) {
        ui.push_id(&project.id, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(
                        self.selected_project.as_ref() == Some(&project.id),
                        RichText::new(&project.name).strong(),
                    )
                    .clicked()
                {
                    self.selected_project = Some(project.id.clone());
                    self.detail_tab = 0;
                }
                ui.label(
                    RichText::new(project.ecosystems.join(" / "))
                        .small()
                        .color(accent(ui)),
                );
                ui.strong(bytes(self.report.project_bytes(&project.id)));
                let mut protected = self.settings.protected.contains(&project.id);
                if ui.checkbox(&mut protected, "Хранить").changed() {
                    self.protect(&project.id, protected);
                }
            });
            ui.add(
                egui::Label::new(
                    RichText::new(format!("{role} · {}", display_path(&project.path)))
                        .small()
                        .color(muted(ui)),
                )
                .truncate(),
            )
            .on_hover_text(project.path.display().to_string());
            ui.label(
                RichText::new(activity_label(project, self.settings.inactive_days))
                    .small()
                    .color(muted(ui)),
            );
            ui.add_space(6.0);
        });
    }

    pub(super) fn git_details(&self, ui: &mut egui::Ui, project: &Project) {
        let git = self
            .report
            .analysis
            .git
            .iter()
            .find(|g| g.project == project.id)
            .or_else(|| {
                self.report
                    .projects
                    .iter()
                    .filter(|p| project.path.starts_with(&p.path) && p.git_common_dir.is_some())
                    .max_by_key(|p| p.path.components().count())
                    .and_then(|p| self.report.analysis.git.iter().find(|g| g.project == p.id))
            });
        if let Some(git) = git {
            ui.label(format!("Последний коммит: {}", date(git.commit)));
            if git.checked {
                ui.colored_label(
                    if git.staged + git.modified + git.untracked == 0 {
                        ACCENT
                    } else {
                        AMBER
                    },
                    format!(
                        "Git: staged {} · modified {} · untracked {}",
                        git.staged, git.modified, git.untracked
                    ),
                );
            }
            ui.label(&git.message);
        } else {
            ui.label("Git-состояние не определено.");
        }
    }

    fn node_name(&self, id: &str) -> String {
        self.report
            .projects
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.name.clone())
            .or_else(|| {
                self.report
                    .resources
                    .iter()
                    .find(|r| r.id == id)
                    .map(|r| format!("{} · {}", r.name, display_path(&r.path)))
            })
            .unwrap_or_else(|| id.trim_start_matches("path:").to_string())
    }

    fn navigate(&mut self, id: &str) {
        if self.report.projects.iter().any(|p| p.id == id) {
            self.selected_project = Some(id.into());
            self.page = Page::Projects;
            self.detail_tab = 2;
        } else if self.report.resources.iter().any(|r| r.id == id) {
            self.selected_resource = Some(id.into());
            self.page = Page::Caches;
        }
    }

    pub(super) fn relations(&mut self, ui: &mut egui::Ui, id: &str) {
        let edges: Vec<_> = self
            .report
            .analysis
            .edges
            .iter()
            .filter(|e| e.from == id || e.to == id)
            .cloned()
            .collect();
        ui.collapsing(
            format!("Доказательства связей · {}", edges.len()),
            |ui| {
                if edges.is_empty() {
                    ui.label("Подтверждённых связей нет; использование неизвестно.");
                }
                for edge in edges {
                    ui.strong(&edge.kind);
                    let other = if edge.from == id {
                        &edge.to
                    } else {
                        &edge.from
                    };
                    if ui
                        .link(format!(
                            "{} {}",
                            if edge.from == id { "→" } else { "←" },
                            self.node_name(other)
                        ))
                        .clicked()
                    {
                        self.navigate(other);
                    }
                    ui.label(RichText::new(&edge.evidence).small());
                    if !edge.source.as_os_str().is_empty() {
                        ui.add(
                            egui::Label::new(
                                RichText::new(edge.source.display().to_string())
                                    .small()
                                    .color(muted(ui)),
                            )
                            .wrap(),
                        );
                    }
                    if edge.matches > 0 {
                        ui.label(format!("Совпадений пакетов: {}", edge.matches));
                    }
                    for example in edge.examples {
                        ui.label(RichText::new(example).small());
                    }
                    ui.separator();
                }
            },
        );
    }

    pub(super) fn default_parts(&mut self, resource: &Resource) {
        let parts = resource
            .measurement
            .parts
            .iter()
            .filter(|p| {
                p.class == analysis::INTERMEDIATE
                    || p.class == analysis::INCREMENTAL
                    || (resource.kind != ResourceKind::Build
                        && resource.kind != ResourceKind::Unverified
                        && p.class == analysis::OTHER)
            })
            .map(|p| p.class.clone())
            .collect();
        self.part_plan.entry(resource.id.clone()).or_insert(parts);
    }

    pub(super) fn resource_parts(&mut self, ui: &mut egui::Ui, resource: &Resource) {
        ui.collapsing("Состав и выбор частей для предпросмотра", |ui| {
            ui.label(RichText::new("Классификация по путям и расширениям, содержимое файлов не проверялось. Выбор только моделирует последствия.").small().color(muted(ui)));
            self.default_parts(resource);
            for part in &resource.measurement.parts {
                let selected = self.part_plan.entry(resource.id.clone()).or_default();
                let mut on = selected.contains(&part.class);
                if ui.checkbox(&mut on, format!("{} · {} · {} файлов", part.class, bytes(part.bytes), part.files)).changed() {
                    if on { selected.insert(part.class.clone()); } else { selected.remove(&part.class); }
                    self.plan.insert(resource.id.clone());
                }
                for sample in &part.examples { ui.add(egui::Label::new(RichText::new(sample.display().to_string()).small().color(muted(ui))).truncate()); }
            }
        });
    }

    pub(super) fn manual_binding(&mut self, ui: &mut egui::Ui, resource: &Resource) {
        if self.running {
            return;
        }
        ui.collapsing("Уточнить связь с проектом вручную", |ui| {
            let projects = self.report.projects.clone();
            egui::ComboBox::from_id_salt(("binding", &resource.id)).selected_text("Связать с проектом…").show_ui(ui, |ui| {
                for project in projects {
                    if ui.selectable_label(false, format!("{} · {}", project.name, display_path(&project.path))).clicked()
                        && !self.settings.bindings.iter().any(|b| b.resource == resource.id && b.project == project.id) {
                            self.settings.bindings.push(ManualBinding { resource: resource.id.clone(), project: project.id }); self.refresh_bindings(); self.persist();
                        }
                }
            });
            for binding in self.settings.bindings.clone().iter().filter(|b| b.resource == resource.id) {
                ui.horizontal_wrapped(|ui| {
                    ui.label(self.node_name(&binding.project));
                    if ui.small_button("Убрать ручную связь").clicked() { self.settings.bindings.retain(|b| b.resource != binding.resource || b.project != binding.project); self.refresh_bindings(); self.persist(); }
                });
            }
            ui.label(RichText::new("Ручная связь распространяет защиту проекта, но не подтверждает возможность восстановления.").small().color(muted(ui)));
        });
    }

    fn refresh_bindings(&mut self) {
        self.report
            .analysis
            .edges
            .retain(|e| e.kind != "Связь пользователя");
        for binding in &self.settings.bindings {
            self.report.analysis.edges.push(Relation {
                from: binding.project.clone(),
                to: binding.resource.clone(),
                kind: "Связь пользователя".into(),
                evidence: "Задана пользователем".into(),
                ..Default::default()
            });
        }
        for r in &mut self.report.resources {
            r.potential_consumers = self
                .report
                .analysis
                .edges
                .iter()
                .filter(|e| {
                    e.to == r.id
                        && !r.owners.contains(&e.from)
                        && self.report.projects.iter().any(|p| p.id == e.from)
                })
                .map(|e| e.from.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            r.protection_scope = self
                .report
                .projects
                .iter()
                .filter(|p| {
                    r.path.starts_with(&p.path)
                        || r.owners.iter().chain(&r.potential_consumers).any(|id| {
                            self.report
                                .projects
                                .iter()
                                .any(|o| &o.id == id && o.path.starts_with(&p.path))
                        })
                })
                .map(|p| p.id.clone())
                .collect();
        }
    }

    pub(super) fn resource_budget(&mut self, ui: &mut egui::Ui, resource: &Resource) {
        ui.collapsing("Бюджет этого ресурса", |ui| {
            let mut mib = self
                .settings
                .resource_budgets
                .get(&resource.id)
                .copied()
                .unwrap_or(0)
                / (1024 * 1024);
            ui.horizontal_wrapped(|ui| {
                ui.label("Лимит, МиБ (0 — отключён)");
                if ui
                    .add(egui::DragValue::new(&mut mib).range(0..=10_000_000))
                    .changed()
                {
                    if mib == 0 {
                        self.settings.resource_budgets.remove(&resource.id);
                    } else {
                        self.settings
                            .resource_budgets
                            .insert(resource.id.clone(), mib * 1024 * 1024);
                    }
                    self.persist();
                }
            });
        });
    }

    pub(super) fn resources_page(&mut self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new(
                "Все найденные сборки, окружения и хранилища. Без владельца ≠ не используется.",
            )
            .color(muted(ui)),
        );
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text("Имя, путь или технология")
                    .desired_width(250.0),
            );
            ui.checkbox(&mut self.unassigned_only, "Без владельца / связи");
        });
        let query = self.query.to_lowercase();
        let mut resources: Vec<_> = self
            .report
            .resources
            .iter()
            .filter(|r| {
                (!self.unassigned_only || r.owners.is_empty() && r.potential_consumers.is_empty())
                    && (query.is_empty()
                        || format!("{} {} {}", r.name, r.path.display(), r.ecosystem)
                            .to_lowercase()
                            .contains(&query))
            })
            .cloned()
            .collect();
        resources.sort_by_key(|r| std::cmp::Reverse(r.measurement.logical_bytes));
        ui.label(format!("Ресурсов: {}", resources.len()));
        if resources.is_empty() {
            empty(
                ui,
                "Ресурсы не найдены",
                "Выберите диск и запустите проверку или измените фильтр.",
            );
        }
        for resource in resources {
            card(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .selectable_label(
                            self.selected_resource.as_ref() == Some(&resource.id),
                            RichText::new(&resource.name).strong(),
                        )
                        .clicked()
                    {
                        self.selected_resource = Some(resource.id.clone());
                    }
                    ui.strong(bytes(resource.measurement.logical_bytes));
                    ui.label(resource.kind.label());
                });
                ui.add(
                    egui::Label::new(
                        RichText::new(display_path(&resource.path))
                            .small()
                            .color(muted(ui)),
                    )
                    .truncate(),
                )
                .on_hover_text(resource.path.display().to_string());
                ui.label(format!(
                    "Владельцев: {} · связей с потребителями: {}",
                    resource.owners.len(),
                    resource.potential_consumers.len()
                ));
                if resource.protected(&self.settings) {
                    ui.colored_label(accent(ui), "Защищён через проект");
                }
                measurement_status(ui, &resource.measurement);
            });
            ui.add_space(6.0);
        }
    }

    pub(super) fn plan_totals(&mut self, ui: &mut egui::Ui, resources: &[Resource]) {
        let (mut selected, mut protected, mut uncertain) = (0u64, 0u64, 0u64);
        let mut affected = BTreeSet::new();
        for r in resources {
            self.default_parts(r);
            let amount: u64 = r
                .measurement
                .parts
                .iter()
                .filter(|p| {
                    self.part_plan
                        .get(&r.id)
                        .is_some_and(|s| s.contains(&p.class))
                })
                .map(|p| p.bytes)
                .sum();
            if r.protected(&self.settings) {
                protected += amount;
            } else if !r.measurement.complete || r.kind == ResourceKind::Unverified {
                uncertain += amount;
            } else {
                selected += amount;
            }
            if amount > 0 {
                affected.extend(analysis::affected(&self.report, r));
            }
        }
        card(ui, |ui| {
            ui.strong(format!(
                "Выбрано частей: {} · защищено: {} · непроверено: {}",
                bytes(selected),
                bytes(protected),
                bytes(uncertain)
            ));
            ui.label("Объёмы логические, hard links между выбранными частями могут повторяться. Защищённые ресурсы показываются отдельно.");
            ui.label(format!(
                "Затрагивает {} проектов/пакетов с учётом обратных локальных зависимостей",
                affected.len()
            ));
            if resources
                .iter()
                .any(|r| r.kind == ResourceKind::SharedCache)
            {
                ui.colored_label(
                    AMBER,
                    "Вне индекса могут оставаться другие потребители общих кэшей.",
                );
            }
        });
        ui.add_space(12.0);
    }

    pub(super) fn alerts(&mut self, ui: &mut egui::Ui) {
        if self.running {
            return;
        }
        let limit = self.settings.budget_gib.saturating_mul(1024 * 1024 * 1024);
        if limit > 0 && self.report.unique_resource_bytes > limit {
            ui.colored_label(
                AMBER,
                format!(
                    "Общий бюджет превышен: {} / {}",
                    bytes(self.report.unique_resource_bytes),
                    bytes(limit)
                ),
            );
        }
        let growth = self
            .previous
            .as_ref()
            .map(|p| analysis::growth(&self.report, p))
            .unwrap_or_default();
        let rising = growth
            .iter()
            .filter(|g| {
                g.delta >= self.settings.growth_alert_mib as i128 * 1024 * 1024 && g.delta > 0
            })
            .count();
        let exceeded = self
            .report
            .resources
            .iter()
            .filter(|r| {
                self.settings
                    .resource_budgets
                    .get(&r.id)
                    .is_some_and(|b| r.measurement.logical_bytes > *b)
            })
            .count();
        if rising + exceeded > 0
            && ui
                .link(format!(
                    "Быстро растут: {rising} · превышен бюджет ресурса: {exceeded} →"
                ))
                .clicked()
        {
            self.page = Page::Growth;
        }
        if self.report.is_partial()
            && ui
                .link("Проверка содержит пропуски — посмотреть область →")
                .clicked()
        {
            self.page = Page::Coverage;
        }
    }

    pub(super) fn growth_page(&mut self, ui: &mut egui::Ui) {
        ui.label("Сравниваются только два завершённых замера одного физического ресурса, одной области и версии правил. Неполные замеры не превращаются в нулевой размер.");
        ui.add_space(10.0);
        let mut changed = false;
        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Общий бюджет, ГиБ (0 — выключен)");
                changed |= ui
                    .add(egui::DragValue::new(&mut self.settings.budget_gib).range(0..=1_000_000))
                    .changed();
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Сигнал прироста за проверку, МиБ");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut self.settings.growth_alert_mib)
                            .range(1..=1_000_000),
                    )
                    .changed();
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Повторять через минут (0 — вручную)");
                changed |= ui
                    .add(egui::DragValue::new(&mut self.settings.rescan_minutes).range(0..=10080))
                    .changed();
            });
            ui.label(RichText::new("Автопроверка работает только пока открыто приложение. Предупреждения отображаются здесь; очистка не запускается. Для отдельного ресурса бюджет задаётся в его карточке.").small().color(muted(ui)));
        });
        if changed {
            self.last_scan = std::time::Instant::now();
            self.persist();
        }
        ui.add_space(12.0);
        self.alerts(ui);
        if let Some(previous) = self.previous.clone() {
            ui.label(format!("Сравнение с {}", date(Some(previous.finished))));
            let mut growth = analysis::growth(&self.report, &previous);
            if growth.is_empty() {
                ui.colored_label(warning_color(ui), "Сопоставимых замеров пока нет: нужна повторная проверка той же области. Частичные ресурсы исключаются.");
            }
            growth.sort_by_key(|g| std::cmp::Reverse(g.delta));
            for g in growth {
                card(ui, |ui| {
                    if ui.link(self.node_name(&g.id)).clicked() {
                        self.navigate(&g.id);
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("{} → {}", bytes(g.previous), bytes(g.current)));
                        ui.colored_label(
                            if g.delta > 0 { AMBER } else { ACCENT },
                            format!(
                                "{}{}",
                                if g.delta >= 0 { "+" } else { "−" },
                                bytes(g.delta.unsigned_abs().min(u64::MAX as u128) as u64)
                            ),
                        );
                    });
                    let fraction = if g.current.max(g.previous) == 0 {
                        0.0
                    } else {
                        g.current as f32 / g.current.max(g.previous) as f32
                    };
                    ui.add(
                        egui::ProgressBar::new(fraction)
                            .desired_width(ui.available_width())
                            .text("Текущий объём относительно большего замера"),
                    );
                });
                ui.add_space(6.0);
            }
            let old: BTreeSet<_> = previous.resources.iter().map(|r| &r.id).collect();
            let new = self
                .report
                .resources
                .iter()
                .filter(|r| !old.contains(&r.id))
                .count();
            let absent = previous
                .resources
                .iter()
                .filter(|r| !self.report.resources.iter().any(|c| c.id == r.id))
                .count();
            ui.label(format!("Новые в индексе: {new} · отсутствуют в текущем индексе: {absent}. Отсутствие не считается освобождённым местом."));
        } else {
            empty(
                ui,
                "Нужны два замера",
                "Повторите сканирование выбранных дисков; затем появятся прирост и уменьшение по ресурсам.",
            );
        }
    }

    pub(super) fn coverage_page(&mut self, ui: &mut egui::Ui) {
        self.disk_selector(ui);
        ui.add_space(16.0);
        ui.collapsing(
            "Дополнительные папки и исключения",
            |ui| {
                if ui.button("Открыть настройки области").clicked() {
                    self.page = Page::Settings;
                }
                for root in &self.settings.roots {
                    ui.label(root.display().to_string());
                }
            },
        );
        ui.separator();
        ui.heading(if self.running {
            "Покрытие текущей проверки — данные уточняются"
        } else {
            "Покрытие последней проверки"
        });
        if self.running {
            ui.label("Подробные пропуски появятся после завершения или остановки проверки.");
        }
        ui.label(format!(
            "Каталогов проверено: {} · повторных физических каталогов: {} · файлов измерено: {}",
            self.report.analysis.directories,
            self.report.analysis.repeated,
            self.report.visited_files
        ));
        ui.label("Повторные ID отсекаются без ограничения глубины. Ссылки внутри результатов сборки не включаются в их размер: они могут вести в исходники или общие хранилища.");
        for warning in &self.report.warnings {
            ui.colored_label(warning_color(ui), warning);
        }
        if self.report.analysis.coverage_omitted > 0 {
            ui.colored_label(
                AMBER,
                format!(
                    "Ещё {} записей пропусков сверх лимита отображения/хранения 2000",
                    self.report.analysis.coverage_omitted
                ),
            );
        }
        for (incomplete, title) in [
            (true, "Непроверенные области"),
            (false, "Ожидаемые исключения и отдельные измерения"),
        ] {
            let entries: Vec<_> = self
                .report
                .analysis
                .coverage
                .iter()
                .filter(|c| c.incomplete == incomplete)
                .collect();
            egui::CollapsingHeader::new(format!("{title} · {}", entries.len()))
                .default_open(incomplete)
                .show(ui, |ui| {
                    for entry in entries {
                        ui.label(
                            RichText::new(entry.path.display().to_string())
                                .small()
                                .strong(),
                        );
                        ui.label(RichText::new(&entry.reason).small().color(if incomplete {
                            AMBER
                        } else {
                            MUTED
                        }));
                        ui.add_space(6.0);
                    }
                });
        }
    }

    pub(super) fn open_snapshot(&mut self, id: i64) {
        if self.running {
            self.message = Some((
                "Дождитесь завершения проверки перед открытием снимка".into(),
                false,
            ));
            return;
        }
        if let Some(store) = &self.store {
            match store.load(id) {
                Ok(report) => {
                    self.previous = store.baseline_before(&report, id).ok().flatten();
                    self.report = report;
                    self.plan.clear();
                    self.part_plan.clear();
                    self.selected_project = None;
                    self.selected_resource = None;
                    self.page = Page::Growth;
                }
                Err(e) => self.message = Some((e, true)),
            }
        }
    }
}
