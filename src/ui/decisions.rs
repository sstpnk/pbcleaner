use super::*;

fn status_color(ui: &egui::Ui, status: Readiness) -> Color32 {
    match status {
        Readiness::Candidate => accent(ui),
        Readiness::Review => warning_color(ui),
        Readiness::Excluded => {
            if ui.visuals().dark_mode {
                Color32::from_rgb(248, 145, 145)
            } else {
                Color32::from_rgb(155, 40, 40)
            }
        }
    }
}

fn chart(ui: &mut egui::Ui, points: &[insights::Point]) {
    let valid: Vec<_> = points.iter().filter_map(|p| p.value).collect();
    if valid.is_empty() {
        ui.label("Сопоставимых полных замеров пока нет.");
        return;
    }
    let maximum = valid.iter().copied().max().unwrap_or(1).max(1);
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width().max(80.0), 110.0),
        egui::Sense::hover(),
    );
    let area = rect.shrink2(Vec2::new(8.0, 12.0));
    let painter = ui.painter();
    painter.line_segment(
        [area.left_bottom(), area.right_bottom()],
        egui::Stroke::new(1.0_f32, muted(ui)),
    );
    let mut previous = None;
    for (index, point) in points.iter().enumerate() {
        let x = area.left()
            + area.width() * index as f32 / (points.len().saturating_sub(1).max(1)) as f32;
        if let Some(value) = point.value {
            let pos = egui::pos2(
                x,
                area.bottom() - area.height() * value as f32 / maximum as f32,
            );
            if let Some(last) = previous {
                painter.line_segment([last, pos], egui::Stroke::new(2.0_f32, accent(ui)));
            }
            painter.circle_filled(pos, 3.0, accent(ui));
            previous = Some(pos);
        } else {
            previous = None;
            painter.text(
                egui::pos2(x, area.bottom()),
                egui::Align2::CENTER_CENTER,
                "×",
                egui::FontId::proportional(14.0),
                warning_color(ui),
            );
        }
    }
    if let Some(pos) = response.hover_pos() {
        let index = (((pos.x - area.left()) / area.width()).clamp(0.0, 1.0)
            * (points.len().saturating_sub(1)) as f32)
            .round() as usize;
        if let Some(p) = points.get(index) {
            response.on_hover_text(format!(
                "{}\n{}\n{}",
                date(Some(p.at)),
                p.value.map(bytes).unwrap_or_else(|| "Не измерено".into()),
                p.reason
            ));
        }
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(format!(
            "{} замеров · шкала 0…{}",
            valid.len(),
            bytes(maximum)
        ));
        if points.iter().any(|p| p.value.is_none()) {
            ui.colored_label(warning_color(ui), "× — пропуск / несопоставимый снимок");
        }
    });
    if let (Some(first), Some(last)) = (valid.first(), valid.last()) {
        let delta = *last as i128 - *first as i128;
        ui.label(format!(
            "{} → {} · {}{} за показанный период",
            bytes(*first),
            bytes(*last),
            if delta >= 0 { "+" } else { "−" },
            bytes(delta.unsigned_abs().min(u64::MAX as u128) as u64)
        ));
    }
}

impl App {
    pub(super) fn begin_resource_refresh(&mut self, ids: Vec<String>, ctx: &egui::Context) {
        if self.running || ids.is_empty() {
            return;
        }
        self.previous = Some(self.report.clone());
        self.running = true;
        self.phase = "Быстрый замер выбранных ресурсов".into();
        self.plan.clear();
        self.part_plan.clear();
        self.cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::sync_channel(128);
        self.scan_receiver = Some(rx);
        let settings = self.settings.clone();
        let previous = self.report.clone();
        let cancel = self.cancel.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let report = std::panic::catch_unwind(|| {
                scanner::refresh_resources(&settings, &previous, &ids, cancel, Some(&tx))
            });
            let _ = match report {
                Ok(report) => tx.send(ScanEvent::Finished(report)),
                Err(_) => tx.send(ScanEvent::Failed(
                    "Ошибка быстрого замера; файлы не изменялись".into(),
                )),
            };
            ctx.request_repaint();
        });
    }

    pub(super) fn assessment_panel(&mut self, ui: &mut egui::Ui, resource: &Resource) {
        let classes = self
            .part_plan
            .get(&resource.id)
            .cloned()
            .unwrap_or_else(|| insights::selected_classes(resource));
        let assessment =
            readiness::evaluate(&self.report, resource, &self.settings, Some(&classes));
        ui.add_space(6.0);
        ui.colored_label(
            status_color(ui, assessment.level),
            RichText::new(assessment.level.label()).strong(),
        );
        ui.label(
            RichText::new("Оценка выбранных/промежуточных частей. Это не разрешение на удаление.")
                .small()
                .color(muted(ui)),
        );
        ui.collapsing("Основания и неизвестные данные", |ui| {
            for reason in assessment.reasons { ui.label(reason); }
            if let Some(audit) = self.report.analysis.audits.iter().find(|a|a.resource==resource.id) {
                ui.label(format!("Проверено: {} · Git-файлов: {}",date(Some(audit.checked_at)),audit.tracked_count));
                for path in &audit.tracked_examples { ui.add(egui::Label::new(RichText::new(display_path(path)).small()).wrap()); }
                if resource.kind==ResourceKind::Dependencies {
                    ui.label(format!("Проверок зависимостей: {} · расхождений: {} · непроверенных условий: {}",audit.dependency_checked,audit.dependency_changed,audit.dependency_unknown));
                    for finding in &audit.findings { ui.label(finding); }
                }
            }
            ui.label(format!("Наблюдение процессов: {}. Установлено инструментов: {}, недоступных командных строк: {}",date(Some(self.report.analysis.processes.checked_at)),self.report.analysis.processes.processes.len(),self.report.analysis.processes.inaccessible));
        });
        if ui
            .add_enabled(
                !self.running,
                egui::Button::new("Быстро измерить этот ресурс заново"),
            )
            .clicked()
        {
            self.begin_resource_refresh(vec![resource.id.clone()], ui.ctx());
        }
    }

    pub(super) fn resource_timeline(&self, ui: &mut egui::Ui, resource: &Resource) {
        ui.collapsing("История объёма ресурса", |ui| {
            let points = insights::series(
                &self.timeline,
                &self.report,
                self.viewed_snapshot,
                &resource.id,
                false,
                self.settings.trend_days,
            );
            chart(ui, &points);
        });
    }

    pub(super) fn project_context_controls(&mut self, ui: &mut egui::Ui, project: &Project) {
        let context = self
            .report
            .analysis
            .contexts
            .iter()
            .find(|c| c.project == project.id)
            .cloned();
        let role = project_context::role(&self.report, &self.settings, &project.id);
        ui.label(RichText::new(role.label()).strong().color(accent(ui)));
        if let Some(context) = context {
            ui.label(RichText::new(context.evidence).small().color(muted(ui)));
        } else {
            ui.label("Назначение ещё не проверено; нужен новый полный скан.");
        }
        ui.collapsing(
            "Уточнить назначение и бюджет проекта",
            |ui| {
                egui::ComboBox::from_id_salt(("project-role", &project.id))
                    .selected_text(if self.settings.project_roles.contains_key(&project.id) {
                        "Назначение указано вручную"
                    } else {
                        "По распознаванию"
                    })
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(
                                !self.settings.project_roles.contains_key(&project.id),
                                "По распознаванию",
                            )
                            .clicked()
                        {
                            self.settings.project_roles.remove(&project.id);
                            self.persist();
                        }
                        for role in [
                            ProjectRole::Working,
                            ProjectRole::Example,
                            ProjectRole::Vendored,
                            ProjectRole::Installed,
                            ProjectRole::Candidate,
                        ] {
                            if ui
                                .selectable_label(
                                    self.settings.project_roles.get(&project.id) == Some(&role),
                                    role.label(),
                                )
                                .clicked()
                            {
                                self.settings.project_roles.insert(project.id.clone(), role);
                                self.persist();
                            }
                        }
                    });
                if let Some(group) = insights::group_for_project(&self.report, &project.id).cloned()
                {
                    self.group_budget(ui, &group);
                }
            },
        );
        if let Some(group) = insights::group_for_project(&self.report, &project.id).cloned() {
            ui.collapsing("История объёма проекта", |ui| {
                let points = insights::series(
                    &self.timeline,
                    &self.report,
                    self.viewed_snapshot,
                    &group.id,
                    true,
                    self.settings.trend_days,
                );
                chart(ui, &points);
            });
        }
    }

    fn group_budget(&mut self, ui: &mut egui::Ui, group: &ProjectGroup) {
        let mut mib = self
            .settings
            .project_budgets
            .get(&group.id)
            .copied()
            .unwrap_or(0)
            / (1024 * 1024);
        ui.label(format!(
            "Бюджет логического проекта {} (все рабочие копии)",
            group.name
        ));
        ui.horizontal_wrapped(|ui| {
            ui.label("МиБ, 0 — выключен");
            if ui
                .add(egui::DragValue::new(&mut mib).range(0..=10_000_000))
                .changed()
            {
                if mib == 0 {
                    self.settings.project_budgets.remove(&group.id);
                } else {
                    self.settings
                        .project_budgets
                        .insert(group.id.clone(), mib * 1024 * 1024);
                }
                self.persist();
            }
        });
        let (size, complete) = insights::group_volume(&self.report, group);
        ui.label(format!(
            "{}{} · общие package caches отдельно",
            if complete {
                ""
            } else {
                "Неполный/смешанный замер: ≥ "
            },
            bytes(size)
        ));
    }

    fn signal_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if self.settings.alerts_paused_until > now() {
                ui.label(format!(
                    "Сигналы на паузе до {}",
                    date(Some(self.settings.alerts_paused_until))
                ));
                if ui.button("Возобновить").clicked() {
                    self.settings.alerts_paused_until = 0;
                    self.persist();
                }
            } else {
                if ui.button("Пауза сигналов на час").clicked() {
                    self.settings.alerts_paused_until = now() + 3600;
                    self.persist();
                }
                if ui.button("На сутки").clicked() {
                    self.settings.alerts_paused_until = now() + 86400;
                    self.persist();
                }
            }
        });
        ui.label(RichText::new("Сигналы показываются внутри окна без повторных всплывающих уведомлений. Пауза не останавливает измерения.").small().color(muted(ui)));
    }

    pub(super) fn decisions_page(&mut self, ui: &mut egui::Ui) {
        ui.label("Основания для пересмотра данных. Учитываются выбранные промежуточные части, потребители, Git и наблюдаемые процессы. Операций удаления нет.");
        self.signal_controls(ui);
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.decision_query)
                    .hint_text("Ресурс, проект, причина")
                    .desired_width(230.0),
            );
            egui::ComboBox::from_id_salt("decision-status")
                .selected_text(
                    [
                        "Все состояния",
                        "Можно рассмотреть",
                        "Нужна проверка",
                        "Исключено",
                    ][self.decision_level],
                )
                .show_ui(ui, |ui| {
                    for (i, s) in [
                        "Все состояния",
                        "Можно рассмотреть",
                        "Нужна проверка",
                        "Исключено",
                    ]
                    .iter()
                    .enumerate()
                    {
                        if ui
                            .selectable_value(&mut self.decision_level, i, *s)
                            .changed()
                        {
                            self.decision_page = 0;
                        }
                    }
                });
        });
        if ui
            .add_enabled(
                !self.running && !self.refresh_selection.is_empty(),
                egui::Button::new(format!(
                    "Измерить выбранные ресурсы ({})",
                    self.refresh_selection.len()
                )),
            )
            .clicked()
        {
            let ids = self.refresh_selection.iter().cloned().collect();
            self.refresh_selection.clear();
            self.begin_resource_refresh(ids, ui.ctx());
        }
        let query = self.decision_query.to_lowercase();
        let items: Vec<_> = insights::recommendations(
            &self.report,
            &self.settings,
            &self.timeline,
            self.viewed_snapshot,
        )
        .into_iter()
        .filter(|r| {
            (self.decision_level == 0
                || matches!(
                    (self.decision_level, r.level),
                    (1, Readiness::Candidate) | (2, Readiness::Review) | (3, Readiness::Excluded)
                ))
                && (query.is_empty()
                    || format!(
                        "{} {} {}",
                        r.title,
                        r.evidence.join(" "),
                        r.resource
                            .as_ref()
                            .map(|id| self.node_name(id))
                            .unwrap_or_default()
                    )
                    .to_lowercase()
                    .contains(&query))
        })
        .collect();
        let pages = items.len().div_ceil(20).max(1);
        self.decision_page = self.decision_page.min(pages - 1);
        ui.horizontal(|ui| {
            ui.label(format!(
                "{} рекомендаций · страница {} / {}",
                items.len(),
                self.decision_page + 1,
                pages
            ));
            if ui
                .add_enabled(self.decision_page > 0, egui::Button::new("←"))
                .clicked()
            {
                self.decision_page -= 1;
            }
            if ui
                .add_enabled(self.decision_page + 1 < pages, egui::Button::new("→"))
                .clicked()
            {
                self.decision_page += 1;
            }
        });
        if self.running {
            ui.colored_label(
                warning_color(ui),
                "Идёт проверка; сведения предыдущего снимка могут измениться.",
            );
        }
        if items.is_empty() {
            empty(
                ui,
                "Рекомендаций пока нет",
                "Выполните полный скан выбранных дисков или измените фильтр.",
            );
        }
        for item in items.into_iter().skip(self.decision_page * 20).take(20) {
            card(ui, |ui| {
                ui.strong(&item.title);
                if let Some(id) = &item.resource {
                    let mut selected = self.refresh_selection.contains(id);
                    if ui
                        .checkbox(&mut selected, "Выбрать для быстрого замера")
                        .changed()
                    {
                        if selected {
                            self.refresh_selection.insert(id.clone());
                        } else {
                            self.refresh_selection.remove(id);
                        }
                    }
                }

                ui.colored_label(status_color(ui, item.level), item.level.label());
                ui.label(format!("Объём для просмотра: {}", bytes(item.amount)));
                if let Some(id) = &item.resource
                    && ui.link(self.node_name(id)).clicked()
                {
                    self.navigate(id);
                }
                if let Some(id) = &item.group
                    && let Some(group) = self
                        .report
                        .analysis
                        .groups
                        .iter()
                        .find(|g| &g.id == id)
                        .cloned()
                {
                    self.group_budget(ui, &group);
                }
                for reason in &item.evidence {
                    ui.label(reason);
                }
                let mut silenced = self.settings.muted_signals.contains(&item.key);
                if ui
                    .checkbox(&mut silenced, "Не сигнализировать об этом условии")
                    .changed()
                {
                    if silenced {
                        self.settings.muted_signals.insert(item.key.clone());
                    } else {
                        self.settings.muted_signals.remove(&item.key);
                    }
                    self.persist();
                }
                if !insights::signal_visible(&self.settings, &item) {
                    ui.label(
                        RichText::new("Сигнал отключён; доказательства доступны для просмотра")
                            .small()
                            .color(muted(ui)),
                    );
                }
                if let Some(id) = &item.resource
                    && ui
                        .add_enabled(!self.running, egui::Button::new("Повторить замер ресурса"))
                        .clicked()
                {
                    self.begin_resource_refresh(vec![id.clone()], ui.ctx());
                }
            });
            ui.add_space(8.0);
        }
    }

    pub(super) fn growth_dashboard(&mut self, ui: &mut egui::Ui) {
        ui.label("История последних сохранённых замеров. Пропуски, отмены и другая область не становятся нулевым размером. Быстрые замеры учитываются только для обновлённых ресурсов.");
        let mut changed = false;
        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Общий бюджет, ГиБ (0 — выключен)");
                changed |= ui
                    .add(egui::DragValue::new(&mut self.settings.budget_gib).range(0..=1_000_000))
                    .changed();
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Порог прироста ресурса, МиБ");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut self.settings.growth_alert_mib)
                            .range(1..=1_000_000),
                    )
                    .changed();
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Повторять через минут, 0 — вручную");
                changed |= ui
                    .add(egui::DragValue::new(&mut self.settings.rescan_minutes).range(0..=10080))
                    .changed();
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Период истории, дней");
                changed |= ui
                    .add(egui::DragValue::new(&mut self.settings.trend_days).range(1..=3650))
                    .changed();
            });
            ui.label(RichText::new("Таймер работает только при открытом приложении. Бюджеты проектов задаются ниже; бюджет ресурса — в его карточке.").small().color(muted(ui)));
        });
        if changed {
            self.last_scan = std::time::Instant::now();
            self.persist();
        }
        self.signal_controls(ui);
        ui.add_space(12.0);
        ui.heading("Проекты");
        let mut groups = self.report.analysis.groups.clone();
        groups.sort_by_key(|g| std::cmp::Reverse(insights::group_volume(&self.report, g).0));
        groups.retain(|g| insights::group_volume(&self.report, g).0 > 0);
        for group in groups.iter().take(12) {
            card(ui, |ui| {
                ui.strong(&group.name);
                self.group_budget(ui, group);
                let points = insights::series(
                    &self.timeline,
                    &self.report,
                    self.viewed_snapshot,
                    &group.id,
                    true,
                    self.settings.trend_days,
                );
                chart(ui, &points);
                if ui.link("Открыть проект и его связи →").clicked()
                    && let Some(id) = group.working_copies.first()
                {
                    self.selected_project = Some(id.clone());
                    self.page = Page::Projects;
                }
            });
            ui.add_space(8.0);
        }
        ui.heading("Ресурсы");
        ui.add(
            egui::TextEdit::singleline(&mut self.decision_query)
                .hint_text("Фильтр истории ресурсов"),
        );
        let query = self.decision_query.to_lowercase();
        let mut resources: Vec<_> = self
            .report
            .resources
            .iter()
            .filter(|r| {
                query.is_empty()
                    || format!("{} {}", r.name, r.path.display())
                        .to_lowercase()
                        .contains(&query)
            })
            .cloned()
            .collect();
        resources.sort_by_key(|r| std::cmp::Reverse(r.measurement.logical_bytes));
        for resource in resources.iter().take(30) {
            card(ui, |ui| {
                if ui.link(self.node_name(&resource.id)).clicked() {
                    self.navigate(&resource.id);
                }
                let points = insights::series(
                    &self.timeline,
                    &self.report,
                    self.viewed_snapshot,
                    &resource.id,
                    false,
                    self.settings.trend_days,
                );
                chart(ui, &points);
            });
            ui.add_space(8.0);
        }
        if resources.len() > 30 {
            ui.label("Показаны 30 крупнейших. Уточните фильтр или откройте историю в карточке нужного ресурса.");
        }
    }
}
