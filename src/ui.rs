use eframe::egui::{self, Color32, RichText, Vec2};
use egui_extras::{Column, TableBuilder};
use pbcleaner::{
    catalog,
    model::*,
    platform,
    scanner::{self, ScanEvent},
    storage::{HistoryEntry, Store},
};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    time::Duration,
};

const ACCENT: Color32 = Color32::from_rgb(0, 111, 101);
const MUTED: Color32 = Color32::from_rgb(100, 116, 128);
const AMBER: Color32 = Color32::from_rgb(159, 92, 12);

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Overview,
    Projects,
    Caches,
    Plan,
    History,
    Settings,
}
#[derive(Clone, Copy)]
enum FolderPurpose {
    Root,
    Exclusion,
    Cache,
}
enum DialogResult {
    Folder(FolderPurpose, Option<PathBuf>),
    Export(Option<PathBuf>),
}

struct App {
    settings: Settings,
    store: Option<Store>,
    data_directory: PathBuf,
    config_error: Option<String>,
    report: ScanReport,
    previous: Option<ScanReport>,
    history: Vec<HistoryEntry>,
    scan_receiver: Option<Receiver<ScanEvent>>,
    dialog_receiver: Option<Receiver<DialogResult>>,
    cancel: Arc<AtomicBool>,
    running: bool,
    page: Page,
    selected_project: Option<String>,
    selected_resource: Option<String>,
    plan: BTreeSet<String>,
    query: String,
    ecosystem: String,
    protected_only: bool,
    old_only: bool,
    largest_first: bool,
    phase: String,
    current: PathBuf,
    files: u64,
    message: Option<(String, bool)>,
    path_input: String,
    detail_tab: usize,
    start_scan: bool,
    first_frame: bool,
    accessibility: bool,
}

impl App {
    fn new(
        cc: &eframe::CreationContext<'_>,
        directory: PathBuf,
        root: Option<PathBuf>,
        scan: bool,
        accessibility: bool,
    ) -> Self {
        startup_trace(&directory, "Loading fonts");
        configure(&cc.egui_ctx);
        let (mut settings, config_error) = match Store::read_settings(&directory) {
            Ok(settings) => (settings, None),
            Err(e) => (Settings::default(), Some(e)),
        };
        if let Some(root) = root
            && !settings.roots.contains(&root)
        {
            settings.roots.push(root);
        }
        for cache in catalog::available_caches() {
            if !settings.caches.iter().any(|c| c.path == cache.path) {
                settings.caches.push(cache);
            }
        }
        let (store, mut error) = match Store::open(directory.clone()) {
            Ok(store) => (Some(store), None),
            Err(error) => (None, Some((format!("Хранилище недоступно: {error}"), true))),
        };
        let previous = store.as_ref().and_then(|store| match store.latest() {
            Ok(report) => report,
            Err(e) => {
                error = Some((format!("Не удалось загрузить индекс: {e}"), true));
                None
            }
        });
        let history = store
            .as_ref()
            .and_then(|store| store.history().ok())
            .unwrap_or_default();
        startup_trace(&directory, "State loaded; applying visuals");
        cc.egui_ctx.set_visuals(if settings.dark_mode {
            egui::Visuals::dark()
        } else {
            light_visuals()
        });
        startup_trace(&directory, "Application initialized");
        Self {
            settings,
            store,
            data_directory: directory,
            config_error,
            report: previous.clone().unwrap_or_default(),
            previous,
            history,
            scan_receiver: None,
            dialog_receiver: None,
            cancel: Arc::new(AtomicBool::new(false)),
            running: false,
            page: Page::Overview,
            selected_project: None,
            selected_resource: None,
            plan: BTreeSet::new(),
            query: String::new(),
            ecosystem: "Все".into(),
            protected_only: false,
            old_only: false,
            largest_first: true,
            phase: String::new(),
            current: PathBuf::new(),
            files: 0,
            message: error,
            path_input: String::new(),
            detail_tab: 0,
            start_scan: scan,
            first_frame: true,
            accessibility,
        }
    }

    fn persist(&mut self) {
        if self.config_error.is_some() {
            self.message = Some(("Исходные настройки повреждены. Изменения действуют только в этой сессии; config.toml не перезаписывается.".into(), true));
            return;
        }
        match self
            .store
            .as_ref()
            .ok_or_else(|| "Хранилище недоступно".to_string())
            .and_then(|store| store.save_settings(&self.settings))
        {
            Ok(()) => {}
            Err(error) => self.message = Some((format!("Настройки не сохранены: {error}"), true)),
        }
    }

    fn begin_scan(&mut self, ctx: &egui::Context) {
        if self.running {
            return;
        }
        if self.settings.roots.is_empty() && !self.settings.caches.iter().any(|c| c.enabled) {
            self.page = Page::Settings;
            self.message = Some((
                "Добавьте папку проектов или включите конкретный источник кэша.".into(),
                false,
            ));
            return;
        }
        self.previous = if self.report.finished != 0 && !self.report.cancelled {
            Some(self.report.clone())
        } else {
            self.previous.take()
        };
        self.report = ScanReport::default();
        self.plan.clear();
        self.running = true;
        self.files = 0;
        self.phase = "Поиск проектов".into();
        self.current = PathBuf::new();
        self.cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::sync_channel(128);
        self.scan_receiver = Some(rx);
        let settings = self.settings.clone();
        let cancel = self.cancel.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(|| scanner::scan(&settings, cancel, Some(&tx)));
            let _ = match result {
                Ok(report) => tx.send(ScanEvent::Finished(report)),
                Err(_) => tx.send(ScanEvent::Failed(
                    "Проверка остановилась из-за внутренней ошибки. Файлы не изменялись.".into(),
                )),
            };
            ctx.request_repaint();
        });
    }

    fn poll(&mut self) {
        let events: Vec<ScanEvent> = self
            .scan_receiver
            .as_ref()
            .map(|r| r.try_iter().take(500).collect())
            .unwrap_or_default();
        for event in events {
            match event {
                ScanEvent::Project(project) => {
                    if let Some(existing) =
                        self.report.projects.iter_mut().find(|p| p.id == project.id)
                    {
                        *existing = project;
                    } else {
                        self.report.projects.push(project);
                    }
                }
                ScanEvent::Resources(resources) => self.report.resources = resources,
                ScanEvent::Resource(resource) => {
                    if let Some(existing) = self
                        .report
                        .resources
                        .iter_mut()
                        .find(|r| r.id == resource.id)
                    {
                        *existing = resource;
                    }
                }
                ScanEvent::Progress {
                    phase,
                    current,
                    files,
                } => {
                    self.phase = phase.into();
                    self.current = current;
                    self.files = files;
                }
                ScanEvent::Finished(report) => {
                    self.running = false;
                    self.files = report.visited_files;
                    if let Some(store) = self.store.as_mut() {
                        if let Err(e) = store.save_scan(&report) {
                            self.message = Some((
                                format!("Результат виден, но индекс не сохранён: {e}"),
                                true,
                            ));
                        }
                        match store.history() {
                            Ok(history) => self.history = history,
                            Err(e) => self.message = Some((e, true)),
                        }
                    }
                    self.report = report;
                    self.scan_receiver = None;
                }
                ScanEvent::Failed(error) => {
                    self.running = false;
                    self.scan_receiver = None;
                    self.message = Some((error, true));
                }
            }
        }
        if let Some(result) = self
            .dialog_receiver
            .as_ref()
            .and_then(|r| r.try_recv().ok())
        {
            self.dialog_receiver = None;
            match result {
                DialogResult::Folder(purpose, Some(path)) => self.add_folder(purpose, path),
                DialogResult::Export(Some(path)) => {
                    match serde_json::to_vec_pretty(&self.report)
                        .map_err(|e| e.to_string())
                        .and_then(|bytes| {
                            platform::atomic_write(&path, &bytes).map_err(|e| e.to_string())
                        }) {
                        Ok(()) => {
                            self.message =
                                Some((format!("Отчёт сохранён: {}", path.display()), false))
                        }
                        Err(e) => self.message = Some((e, true)),
                    }
                }
                _ => {}
            }
        }
    }

    fn add_folder(&mut self, purpose: FolderPurpose, path: PathBuf) {
        if self.running {
            return;
        }
        if !path.is_absolute()
            || !platform::local_path(&path)
            || !platform::plain_metadata(&path).is_ok_and(|m| m.is_dir())
        {
            self.message = Some(("Нужна существующая локальная папка без перенаправления через ссылки и облачные placeholders.".into(), true));
            return;
        }
        let path = platform::normalized(&path);
        if matches!(purpose, FolderPurpose::Cache) {
            if !self.settings.caches.iter().any(|c| c.path == path) {
                self.settings.caches.push(CacheLocation {
                    name: path.file_name().unwrap_or_default().to_string_lossy().to_string(),
                    path,
                    ecosystem: "Неизвестно".into(),
                    explanation: "Источник явно добавлен пользователем. Назначение, восстановимость и потребители не подтверждены; только измерение.".into(),
                    verified_role: false,
                    enabled: true,
                    source_url: String::new(),
                });
                self.persist();
            }
            return;
        }
        let paths = match purpose {
            FolderPurpose::Root => &mut self.settings.roots,
            FolderPurpose::Exclusion => &mut self.settings.excluded,
            FolderPurpose::Cache => unreachable!(),
        };
        if !paths.contains(&path) {
            paths.push(path);
            self.persist();
        }
    }

    fn pick_folder(&mut self, purpose: FolderPurpose) {
        let (tx, rx) = mpsc::channel();
        self.dialog_receiver = Some(rx);
        std::thread::spawn(move || {
            let path = rfd::FileDialog::new()
                .set_title("pbcleaner — выбрать папку")
                .pick_folder();
            let _ = tx.send(DialogResult::Folder(purpose, path));
        });
    }

    fn export(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.dialog_receiver = Some(rx);
        std::thread::spawn(move || {
            let path = rfd::FileDialog::new()
                .set_title("Отчёт содержит локальные пути — сохраните для личного использования")
                .set_file_name("pbcleaner-inventory.json")
                .add_filter("JSON", &["json"])
                .save_file();
            let _ = tx.send(DialogResult::Export(path));
        });
    }

    fn sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("navigation")
            .exact_width(190.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(if self.settings.dark_mode {
                        Color32::from_rgb(21, 31, 37)
                    } else {
                        Color32::from_rgb(235, 240, 239)
                    })
                    .inner_margin(18),
            )
            .show(ctx, |ui| {
                ui.add_space(12.0);
                ui.label(RichText::new("pbcleaner").size(25.0).strong().color(ACCENT));
                ui.label(RichText::new("ПОРЯДОК В ПРОЕКТАХ").size(9.5).color(MUTED));
                ui.add_space(35.0);
                for (page, label, caption) in [
                    (Page::Overview, "Обзор", "Объём и состояние"),
                    (Page::Projects, "Проекты", "Рабочие копии и сборки"),
                    (Page::Caches, "Общие кэши", "Хранилища инструментов"),
                    (Page::Plan, "Предпросмотр", "Последствия очистки"),
                    (Page::History, "Журнал", "История проверок"),
                    (Page::Settings, "Настройки", "Область и исключения"),
                ] {
                    let selected = self.page == page;
                    let response = ui.add_sized(
                        [154.0, 34.0],
                        egui::Button::new(RichText::new(label).size(15.0).color(if selected {
                            Color32::WHITE
                        } else if self.settings.dark_mode {
                            Color32::LIGHT_GRAY
                        } else {
                            Color32::from_rgb(44, 62, 70)
                        }))
                        .fill(if selected {
                            ACCENT
                        } else {
                            Color32::TRANSPARENT
                        })
                        .corner_radius(6),
                    );
                    if response.clicked() {
                        self.page = page;
                    }
                    ui.label(RichText::new(caption).size(10.0).color(MUTED));
                    ui.add_space(12.0);
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.label(
                        RichText::new(format!("v{} · Windows", env!("CARGO_PKG_VERSION")))
                            .size(11.0)
                            .color(MUTED),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Только инвентаризация\nУдаление отсутствует")
                            .size(12.0)
                            .color(ACCENT),
                    );
                });
            });
    }

    fn toolbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("toolbar").frame(egui::Frame::new().fill(ctx.style().visuals.panel_fill).inner_margin(egui::Margin::symmetric(24, 16))).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(match self.page { Page::Overview => "Обзор", Page::Projects => "Проекты", Page::Caches => "Общие кэши", Page::Plan => "Предпросмотр последствий", Page::History => "Журнал проверок", Page::Settings => "Настройки" }).size(24.0).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.running {
                        if ui.button("Остановить").clicked() { self.cancel.store(true, Ordering::Relaxed); self.phase = "Останавливаем…".into(); }
                        ui.spinner();
                    } else if ui.add(egui::Button::new(RichText::new("Сканировать").color(Color32::WHITE)).fill(ACCENT).min_size(Vec2::new(126.0, 34.0))).clicked() { self.begin_scan(ctx); }
                    if ui.add_enabled(!self.running && self.dialog_receiver.is_none(), egui::Button::new("Добавить папку").min_size(Vec2::new(120.0, 34.0))).clicked() { self.pick_folder(FolderPurpose::Root); }
                });
            });
            ui.add_space(6.0);
            ui.label(RichText::new(if self.running { format!("{} · файлов: {}", self.phase, self.files) } else if self.report.finished > 0 { format!("Последняя проверка: {} · {:.1} с · {}", date(Some(self.report.finished)), self.report.elapsed_ms as f64 / 1000.0, if self.report.cancelled { "отменена" } else if self.report.is_partial() { "частичные данные" } else { "завершена" }) } else { "Выберите папки проектов и источники кэшей. Проверка начнётся по вашей команде.".into() }).size(12.0).color(MUTED));
        });
    }

    fn overview(&mut self, ui: &mut egui::Ui) {
        if self.report.projects.is_empty()
            && self.report.resources.is_empty()
            && !self.running
            && self.report.finished == 0
        {
            ui.add_space(35.0);
            ui.label(
                RichText::new("Знайте, что занимает место.")
                    .size(31.0)
                    .strong(),
            );
            ui.add_space(10.0);
            ui.label(
                RichText::new("Сборки, зависимости и кэши — с привязкой к вашим проектам.")
                    .size(17.0)
                    .color(MUTED),
            );
            ui.add_space(28.0);
            card(ui, |ui| {
                ui.strong("Начните с папок, в которых хранится код");
                ui.label("pbcleaner найдёт Rust, Node.js, Python и Gradle-проекты, посчитает объёмы и объяснит последствия возможной очистки.");
                ui.add_space(14.0);
                if ui.button("Настроить область проверки").clicked() {
                    self.page = Page::Settings;
                }
                ui.add_space(8.0);
                ui.label(RichText::new("В этой версии нет операций удаления. Содержимое исходников, чатов и секретов не индексируется.").color(MUTED));
            });
            return;
        }
        let local: u64 = self
            .report
            .resources
            .iter()
            .filter(|r| !r.owners.is_empty())
            .map(|r| r.measurement.logical_bytes)
            .sum();
        let shared: u64 = self
            .report
            .resources
            .iter()
            .filter(|r| r.owners.is_empty())
            .map(|r| r.measurement.logical_bytes)
            .sum();
        ui.columns(3, |columns| {
            metric(
                &mut columns[0],
                "ПРОЕКТЫ",
                &self.report.projects.len().to_string(),
                &format!("Корней в области: {}", self.settings.roots.len()),
            );
            metric(
                &mut columns[1],
                "ЛОКАЛЬНЫЕ РЕСУРСЫ",
                &bytes(local),
                "Сборки, окружения и кэши проектов",
            );
            metric(
                &mut columns[2],
                "ОБЩИЕ ХРАНИЛИЩА",
                &bytes(shared),
                "Потенциально несколько потребителей",
            );
        });
        ui.add_space(22.0);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("Объём ресурсов без повторных файлов");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(if self.running {
                            "Считается…".into()
                        } else {
                            bytes(self.report.unique_resource_bytes)
                        })
                        .size(22.0)
                        .color(ACCENT),
                    );
                });
            });
            ui.label(RichText::new("Логические байты с учётом file identity и hard links. Это не обещание освобождаемого места: выделенный размер, сжатие и sparse files пока не измеряются.").size(12.0).color(MUTED));
            if self.report.identity_unknown > 0 {
                ui.label(
                    RichText::new(format!(
                        "У {} файлов identity недоступен: общий объём приблизительный.",
                        self.report.identity_unknown
                    ))
                    .color(AMBER),
                );
            }
        });
        ui.add_space(22.0);
        ui.horizontal(|ui| {
            ui.heading("На что обратить внимание");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.link("Все проекты →").clicked() {
                    self.page = Page::Projects;
                }
            });
        });
        ui.add_space(8.0);
        let mut projects: Vec<Project> = self.report.projects.clone();
        projects.sort_by_key(|p| std::cmp::Reverse(self.report.project_bytes(&p.id)));
        for project in projects.iter().take(6) {
            let size = self.report.project_bytes(&project.id);
            if size == 0 {
                continue;
            }
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .selectable_label(false, RichText::new(&project.name).strong())
                        .clicked()
                    {
                        self.selected_project = Some(project.id.clone());
                        self.page = Page::Projects;
                    }
                    ui.label(
                        RichText::new(project.ecosystems.join(" · "))
                            .small()
                            .color(MUTED),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.strong(bytes(size));
                    });
                });
                ui.label(
                    RichText::new(if self.settings.protected.contains(&project.id) {
                        "Проект защищён. Общие связанные ресурсы также отмечены защитой.".into()
                    } else {
                        format!(
                            "{} · сначала просмотрите состав и последствия",
                            activity_label(project, self.settings.inactive_days)
                        )
                    })
                    .color(MUTED)
                    .size(12.0),
                );
            });
            ui.add_space(6.0);
        }
        if !self.report.warnings.is_empty() {
            ui.add_space(18.0);
            ui.collapsing(
                format!("Ограничения проверки ({})", self.report.warnings.len()),
                |ui| {
                    for warning in &self.report.warnings {
                        ui.label(RichText::new(warning).small().color(AMBER));
                    }
                },
            );
        }
        ui.add_space(12.0);
        if ui
            .add_enabled(
                self.report.finished > 0 && self.dialog_receiver.is_none(),
                egui::Button::new("Экспортировать JSON…"),
            )
            .clicked()
        {
            self.export();
        }
        ui.label(
            RichText::new(
                "Экспорт содержит локальные пути. Перед передачей другим проверьте его содержимое.",
            )
            .small()
            .color(MUTED),
        );
    }

    fn projects(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text("Имя, путь или технология")
                    .desired_width(240.0),
            );
            egui::ComboBox::from_id_salt("ecosystem")
                .selected_text(&self.ecosystem)
                .show_ui(ui, |ui| {
                    for label in ["Все", "Rust", "Node.js", "Python", "Gradle", "Git"] {
                        ui.selectable_value(&mut self.ecosystem, label.into(), label);
                    }
                });
            ui.checkbox(&mut self.protected_only, "Защищённые");
            ui.checkbox(&mut self.old_only, "Давно не менялись");
        });
        ui.add_space(10.0);
        let query = self.query.to_lowercase();
        let mut projects: Vec<Project> = self
            .report
            .projects
            .iter()
            .filter(|p| {
                (query.is_empty()
                    || format!("{} {} {}", p.name, p.path.display(), p.ecosystems.join(" "))
                        .to_lowercase()
                        .contains(&query))
                    && (self.ecosystem == "Все" || p.ecosystems.contains(&self.ecosystem))
                    && (!self.protected_only || self.settings.protected.contains(&p.id))
                    && (!self.old_only || is_old(p, self.settings.inactive_days))
            })
            .cloned()
            .collect();
        if self.largest_first {
            projects.sort_by_key(|p| std::cmp::Reverse(self.report.project_bytes(&p.id)));
        } else {
            projects.sort_by_key(|p| p.name.to_lowercase());
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Проектов: {}", projects.len())).color(MUTED));
            ui.checkbox(&mut self.largest_first, "Сначала большие");
        });
        if projects.is_empty() {
            empty(
                ui,
                if self.running {
                    "Ищем проекты…"
                } else {
                    "Проекты не найдены"
                },
                "Проверьте выбранные папки, глубину поиска и фильтры.",
            );
            return;
        }
        let compact = ui.available_width() < 850.0;
        let table = TableBuilder::new(ui)
            .id_salt(("projects", compact))
            .striped(true)
            .resizable(true)
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::remainder().at_least(150.0))
            .column(Column::initial(90.0))
            .column(Column::initial(100.0));
        let table = if compact {
            table
        } else {
            table
                .column(Column::initial(145.0))
                .column(Column::initial(90.0))
        };
        table.header(30.0, |mut header| { for title in ["Проект / рабочая копия", "Технология", "Ресурсы"] { header.col(|ui| { ui.strong(title); }); } if !compact { for title in ["Активность", "Защита"] { header.col(|ui| { ui.strong(title); }); } } })
            .body(|body| { body.rows(48.0, projects.len(), |mut row| {
                let project = &projects[row.index()];
                row.col(|ui| { ui.vertical(|ui| {
                    if ui.selectable_label(self.selected_project.as_ref() == Some(&project.id), RichText::new(&project.name).strong()).clicked() { self.selected_project = Some(project.id.clone()); self.detail_tab = 0; }
                    ui.add(egui::Label::new(RichText::new(display_path(&project.path)).size(10.0).color(MUTED)).truncate()).on_hover_text(project.path.display().to_string());
                }); });
                row.col(|ui| { ui.label(project.ecosystems.join(" / ")); });
                row.col(|ui| { if project.source.measured { ui.strong(bytes(self.report.project_bytes(&project.id))); } else { ui.label("Считается…"); } });
                if !compact {
                row.col(|ui| { ui.label(RichText::new(activity_label(project, self.settings.inactive_days)).size(12.0)).on_hover_text(format!("Изменения файлов вне известных outputs: {}\nHEAD reflog: {}\nЛокальные изменения Git и дата коммита отдельно не проверяются.", date(project.source.last_modified), date(project.git_activity))); });
                row.col(|ui| {
                    let mut protected = self.settings.protected.contains(&project.id);
                    if ui.checkbox(&mut protected, "Хранить").changed() { self.protect(&project.id, protected); }
                });
                }
            }); });
    }

    fn protect(&mut self, id: &str, protect: bool) {
        if protect {
            self.settings.protected.insert(id.into());
        } else {
            self.settings.protected.remove(id);
        }
        self.persist();
    }

    fn details(&mut self, ui: &mut egui::Ui) {
        if let Some(project) = self
            .selected_project
            .as_ref()
            .and_then(|id| self.report.projects.iter().find(|p| &p.id == id))
            .cloned()
        {
            ui.horizontal(|ui| {
                ui.heading(&project.name);
                if ui.small_button("Закрыть").clicked() {
                    self.selected_project = None;
                }
            });
            ui.label(RichText::new(project.ecosystems.join(" · ")).color(ACCENT));
            ui.add_space(8.0);
            ui.add(egui::Label::new(display_path(&project.path)).wrap());
            ui.horizontal(|ui| {
                if ui.button("Открыть папку").clicked()
                    && let Err(e) = platform::open_folder(&project.path)
                {
                    self.message = Some((e.to_string(), true));
                }
                if ui.button("Копировать путь").clicked() {
                    ui.ctx().copy_text(project.path.display().to_string());
                }
            });
            let mut protected = self.settings.protected.contains(&project.id);
            if ui
                .checkbox(&mut protected, "Защитить проект и связанные ресурсы")
                .changed()
            {
                self.protect(&project.id, protected);
            }
            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                for (index, label) in ["Данные", "Активность", "Связи"].iter().enumerate()
                {
                    ui.selectable_value(&mut self.detail_tab, index, *label);
                }
            });
            ui.separator();
            match self.detail_tab {
                0 => {
                    ui.label(format!(
                        "Файлы проекта вне outputs: {}",
                        bytes(project.source.logical_bytes)
                    ));
                    measurement_status(ui, &project.source);
                    ui.add_space(10.0);
                    let resources: Vec<Resource> = self
                        .report
                        .resources
                        .iter()
                        .filter(|r| {
                            r.owners.contains(&project.id)
                                || r.potential_consumers.contains(&project.id)
                        })
                        .cloned()
                        .collect();
                    if resources.is_empty() {
                        ui.label("Известные ресурсы не найдены. Это не означает, что у проекта нет других outputs.");
                    }
                    for resource in &resources {
                        self.resource_card(ui, resource);
                        ui.add_space(8.0);
                    }
                }
                1 => {
                    ui.strong("Наблюдаемые сигналы");
                    ui.label(format!(
                        "Изменения файлов: {}",
                        date(project.source.last_modified)
                    ));
                    ui.label(format!("Git HEAD reflog: {}", date(project.git_activity)));
                    ui.label(format!(
                        "Ветка: {}",
                        project.branch.as_deref().unwrap_or("Не определена")
                    ));
                    ui.add_space(12.0);
                    ui.label("Дата коммита и Git dirty status в этой сборке не определяются. Недоступные данные не считаются признаком заброшенности.");
                    ui.label(RichText::new("Активность отражает изменения файлов вне известных outputs, а не время последнего открытия проекта.").color(MUTED));
                    for notice in &project.notices {
                        ui.add_space(8.0);
                        ui.label(RichText::new(notice).color(AMBER));
                    }
                }
                _ => {
                    if let Some(parent) = project
                        .workspace
                        .as_ref()
                        .and_then(|id| self.report.projects.iter().find(|p| &p.id == id))
                    {
                        ui.label(format!("Workspace: {}", parent.name));
                    }
                    if let Some(common) = &project.git_common_dir {
                        ui.strong("Git common directory");
                        ui.label(common.display().to_string());
                        for related in self.report.projects.iter().filter(|p| {
                            p.id != project.id && p.git_common_dir.as_ref() == Some(common)
                        }) {
                            ui.label(format!(
                                "Связанная рабочая копия: {}",
                                related.path.display()
                            ));
                        }
                    }
                    ui.add_space(12.0);
                    ui.strong("Объявленные локальные зависимости");
                    if project.dependencies.is_empty() {
                        ui.label("Не найдены в поддерживаемых декларациях.");
                    }
                    for dependency in &project.dependencies {
                        ui.label(dependency.display().to_string());
                    }
                    ui.add_space(12.0);
                    ui.label(RichText::new("Связь с общим package cache обозначает потенциальное использование. Полный граф потребителей неизвестен.").color(MUTED));
                }
            }
        } else if let Some(resource) = self
            .selected_resource
            .as_ref()
            .and_then(|id| self.report.resources.iter().find(|r| &r.id == id))
            .cloned()
        {
            ui.horizontal(|ui| {
                ui.heading("О ресурсе");
                if ui.small_button("Закрыть").clicked() {
                    self.selected_resource = None;
                }
            });
            self.resource_card(ui, &resource);
        }
    }

    fn resource_card(&mut self, ui: &mut egui::Ui, resource: &Resource) {
        card(ui, |ui| {
            ui.strong(&resource.name);
            ui.label(
                RichText::new(resource.kind.label())
                    .size(11.0)
                    .color(ACCENT),
            );
            ui.add(egui::Label::new(display_path(&resource.path)).wrap());
            ui.label(
                RichText::new(if resource.measurement.measured {
                    bytes(resource.measurement.logical_bytes)
                } else if resource.in_scope && self.running {
                    "Считается…".into()
                } else {
                    "Не измерено".into()
                })
                .size(20.0)
                .strong(),
            );
            measurement_status(ui, &resource.measurement);
            if resource.protected(&self.settings) {
                ui.label(RichText::new("Связан с защищённым проектом").color(ACCENT));
            }
            ui.add_space(6.0);
            ui.strong("Почему найдено");
            ui.label(&resource.evidence);
            if !resource.source_url.is_empty() {
                ui.hyperlink_to("Правило в upstream →", &resource.source_url);
            }
            ui.add_space(8.0);
            ui.strong("Последствия возможной очистки");
            ui.label(resource.kind.impact());
            if !resource.measurement.review_paths.is_empty() {
                ui.label(RichText::new("Есть файлы, требующие отдельной проверки:").color(AMBER));
                for path in &resource.measurement.review_paths {
                    ui.label(
                        RichText::new(path.display().to_string())
                            .size(11.0)
                            .color(AMBER),
                    );
                }
            }
            for owner in &resource.owners {
                if let Some(project) = self.report.projects.iter().find(|p| &p.id == owner) {
                    ui.label(format!("Подтверждённая привязка: {}", project.name));
                }
            }
            if resource.owners.is_empty() {
                ui.label(format!(
                    "Потенциальных потребителей в области: {}",
                    resource.potential_consumers.len()
                ));
                ui.label(
                    RichText::new("Другие потребители и активные процессы не проверены.")
                        .small()
                        .color(AMBER),
                );
            }
            let mut selected = self.plan.contains(&resource.id);
            if ui
                .checkbox(&mut selected, "Добавить в предпросмотр")
                .changed()
            {
                if selected {
                    self.plan.insert(resource.id.clone());
                } else {
                    self.plan.remove(&resource.id);
                }
            }
            if ui.small_button("Копировать путь").clicked() {
                ui.ctx().copy_text(resource.path.display().to_string());
            }
        });
    }

    fn caches(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Точные источники включаются в настройках. Граф потребителей общих кэшей заведомо неполный.").color(MUTED));
        ui.add_space(14.0);
        let resources: Vec<Resource> = self
            .report
            .resources
            .iter()
            .filter(|r| r.owners.is_empty())
            .cloned()
            .collect();
        if resources.is_empty() {
            empty(
                ui,
                "Кэши ещё не проверены",
                "Включите нужные источники в настройках и запустите сканирование.",
            );
            if ui.button("Выбрать источники").clicked() {
                self.page = Page::Settings;
            }
            return;
        }
        for resource in &resources {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .selectable_label(
                            self.selected_resource.as_ref() == Some(&resource.id),
                            RichText::new(&resource.name).strong(),
                        )
                        .clicked()
                    {
                        self.selected_resource = Some(resource.id.clone());
                        self.selected_project = None;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.strong(if resource.measurement.measured {
                            bytes(resource.measurement.logical_bytes)
                        } else {
                            "Не измерено".into()
                        });
                    });
                });
                ui.add(
                    egui::Label::new(
                        RichText::new(display_path(&resource.path))
                            .small()
                            .color(MUTED),
                    )
                    .truncate(),
                )
                .on_hover_text(resource.path.display().to_string());
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!(
                        "{} потенциальных потребителей",
                        resource.potential_consumers.len()
                    ));
                    if resource.protected(&self.settings) {
                        ui.colored_label(ACCENT, "Есть защита");
                    }
                    if !resource.measurement.complete {
                        ui.colored_label(AMBER, "Неполные данные");
                    }
                });
            });
            ui.add_space(8.0);
        }
    }

    fn preview(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            ui.strong("Только просмотр последствий");
            ui.label("В этой версии нет удаления и команды выполнения. Предпросмотр помогает разобраться в составе данных; выбранный объём не является оценкой освобождаемого места.");
        });
        ui.add_space(16.0);
        let resources: Vec<Resource> = self
            .report
            .resources
            .iter()
            .filter(|r| self.plan.contains(&r.id))
            .cloned()
            .collect();
        if resources.is_empty() {
            empty(
                ui,
                "Ресурсы не выбраны",
                "Откройте карточку проекта или общего кэша и добавьте ресурс в предпросмотр.",
            );
        }
        for resource in &resources {
            self.resource_card(ui, resource);
            ui.add_space(10.0);
        }
    }

    fn history_page(&self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Сохраняются последние 30 проверок. Отменённая проверка не заменяет последнюю полную.").color(MUTED));
        ui.add_space(16.0);
        if self.history.is_empty() {
            empty(
                ui,
                "Проверок пока нет",
                "Журнал появится после первого сканирования.",
            );
        }
        for entry in &self.history {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(date(Some(entry.started)));
                    ui.colored_label(
                        if entry.status == "Завершено" {
                            ACCENT
                        } else {
                            AMBER
                        },
                        &entry.status,
                    );
                });
                ui.label(format!(
                    "Проекты: {} · ресурсы: {} · {} · {:.1} с",
                    entry.projects,
                    entry.resources,
                    bytes(entry.bytes),
                    entry.elapsed_ms as f64 / 1000.0
                ));
            });
            ui.add_space(8.0);
        }
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        ui.heading("Папки проектов");
        ui.label(
            RichText::new(
                "Только выбранные локальные папки. Ссылки и облачные placeholders не обходятся.",
            )
            .color(MUTED),
        );
        ui.add_space(8.0);
        let mut changed = false;
        ui.add_enabled_ui(!self.running, |ui| {
            let mut remove = None;
            for (index, root) in self.settings.roots.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(display_path(root));
                    if ui.small_button("Убрать").clicked() {
                        remove = Some(index);
                    }
                });
            }
            if let Some(index) = remove {
                self.settings.roots.remove(index);
                changed = true;
            }
            ui.horizontal(|ui| {
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.path_input)
                        .hint_text("Полный путь к папке")
                        .desired_width(350.0),
                );
                if ui.button("Добавить путь").clicked()
                    || (response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                {
                    let path = PathBuf::from(self.path_input.trim().trim_matches('"'));
                    self.add_folder(FolderPurpose::Root, path);
                    self.path_input.clear();
                }
                if ui
                    .add_enabled(self.dialog_receiver.is_none(), egui::Button::new("Обзор…"))
                    .clicked()
                {
                    self.pick_folder(FolderPurpose::Root);
                }
            });
        });
        ui.add_space(24.0);
        ui.heading("Источники общих кэшей");
        ui.label(RichText::new("Показаны существующие точные пути из проверенных upstream-каталогов. По умолчанию всё выключено.").color(MUTED));
        ui.add_space(8.0);
        ui.add_enabled_ui(!self.running, |ui| {
            if self.settings.caches.is_empty() {
                ui.label("Поддержанные источники не найдены в типовых местах.");
            }
            for cache in &mut self.settings.caches {
                ui.push_id(&cache.path, |ui| {
                    changed |= ui.checkbox(&mut cache.enabled, &cache.name).changed();
                    ui.add(
                        egui::Label::new(
                            RichText::new(display_path(&cache.path))
                                .size(10.5)
                                .color(MUTED),
                        )
                        .truncate(),
                    )
                    .on_hover_text(format!(
                        "{}\n{}",
                        cache.path.display(),
                        cache.explanation
                    ));
                });
                ui.add_space(5.0);
            }
        });
        ui.add_space(20.0);
        if ui
            .add_enabled(
                !self.running && self.dialog_receiver.is_none(),
                egui::Button::new("Добавить свой источник кэша…"),
            )
            .clicked()
        {
            self.pick_folder(FolderPurpose::Cache);
        }
        ui.label(
            RichText::new(
                "Свой источник будет отмечен как непроверенный. Его содержимое только измеряется.",
            )
            .small()
            .color(MUTED),
        );
        ui.add_space(20.0);
        ui.heading("Исключения и параметры");
        ui.add_enabled_ui(!self.running, |ui| {
            let mut remove = None;
            for (i, path) in self.settings.excluded.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(path.display().to_string());
                    if ui.small_button("Убрать исключение").clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = remove {
                self.settings.excluded.remove(i);
                changed = true;
            }
            if ui
                .add_enabled(
                    self.dialog_receiver.is_none(),
                    egui::Button::new("Исключить папку…"),
                )
                .clicked()
            {
                self.pick_folder(FolderPurpose::Exclusion);
            }
            ui.add_space(10.0);
            changed |= ui
                .add(
                    egui::Slider::new(&mut self.settings.max_depth, 1..=24)
                        .text("Глубина поиска проектов"),
                )
                .changed();
            changed |= ui
                .add(
                    egui::Slider::new(&mut self.settings.workers, 1..=8)
                        .text("Задач измерения одновременно"),
                )
                .changed();
            changed |= ui
                .add(
                    egui::Slider::new(&mut self.settings.inactive_days, 1..=365)
                        .text("Дней без наблюдаемых изменений"),
                )
                .changed();
        });
        if ui
            .checkbox(&mut self.settings.dark_mode, "Тёмная тема")
            .changed()
        {
            ui.ctx().set_visuals(if self.settings.dark_mode {
                egui::Visuals::dark()
            } else {
                light_visuals()
            });
            changed = true;
        }
        ui.add_space(18.0);
        ui.label(RichText::new("Данные приложения").strong());
        ui.label(self.data_directory.display().to_string());
        ui.label(RichText::new("Индекс SQLite и config.toml хранятся локально. Автоматический запуск, удаление и передача данных отсутствуют.").small().color(MUTED));
        if changed {
            self.persist();
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.accessibility {
            ctx.disable_accesskit();
        }
        if self.first_frame {
            startup_trace(&self.data_directory, "First frame: polling");
        }
        self.poll();
        if self.start_scan {
            self.start_scan = false;
            self.begin_scan(ctx);
        }
        self.sidebar(ctx);
        if self.first_frame {
            startup_trace(&self.data_directory, "First frame: toolbar");
        }
        self.toolbar(ctx);
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("READ ONLY").small().strong().color(ACCENT));
                if self.running {
                    ui.add(egui::Label::new(self.current.display().to_string()).truncate());
                } else {
                    ui.label(
                        RichText::new(
                            "Данные проверки локальны · правила имеют ссылки на источники",
                        )
                        .small()
                        .color(MUTED),
                    );
                }
            });
        });
        if (self.page == Page::Projects && self.selected_project.is_some())
            || (self.page == Page::Caches && self.selected_resource.is_some())
        {
            egui::SidePanel::right("details")
                .default_width(370.0)
                .min_width(300.0)
                .max_width(600.0)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("detail_scroll")
                        .show(ui, |ui| {
                            ui.add_space(16.0);
                            self.details(ui);
                        });
                });
        }
        egui::CentralPanel::default().frame(egui::Frame::new().fill(ctx.style().visuals.panel_fill).inner_margin(24)).show(ctx, |ui| {
            if let Some(error) = &self.config_error {
                ui.colored_label(AMBER, format!("Настройки не прочитаны: {error}. Исходный файл сохранён; изменения только в сессии."));
            }
            if let Some((text, is_error)) = self.message.clone() {
                ui.horizontal_wrapped(|ui| { ui.colored_label(if is_error { AMBER } else { ACCENT }, text); if ui.small_button("Скрыть").clicked() { self.message = None; } });
                ui.add_space(10.0);
            }
            if self.page == Page::Projects { self.projects(ui); }
            else { egui::ScrollArea::vertical().id_salt("main_scroll").show(ui, |ui| {
                match self.page { Page::Overview => self.overview(ui), Page::Caches => self.caches(ui), Page::Plan => self.preview(ui), Page::History => self.history_page(ui), Page::Settings => self.settings_page(ui), Page::Projects => {} }
            }); }
        });
        if self.running || self.dialog_receiver.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            self.cancel.store(true, Ordering::Relaxed);
        }
        if self.first_frame {
            startup_trace(&self.data_directory, "First frame submitted");
            self.first_frame = false;
        }
    }
}

fn configure(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    if let Ok(bytes) = std::fs::read("C:\\Windows\\Fonts\\segoeui.ttf") {
        fonts
            .font_data
            .insert("Segoe UI".into(), egui::FontData::from_owned(bytes).into());
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, "Segoe UI".into());
    }
    ctx.set_fonts(fonts);
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(10.0, 7.0);
    style.spacing.button_padding = Vec2::new(12.0, 7.0);
    style
        .text_styles
        .insert(egui::TextStyle::Body, egui::FontId::proportional(14.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, egui::FontId::proportional(13.0));
    ctx.set_style(style);
}

fn light_visuals() -> egui::Visuals {
    let mut v = egui::Visuals::light();
    v.panel_fill = Color32::from_rgb(247, 249, 248);
    v.window_fill = Color32::WHITE;
    v.selection.bg_fill = Color32::from_rgb(201, 230, 222);
    v.selection.stroke.color = Color32::from_rgb(20, 75, 63);
    v.hyperlink_color = ACCENT;
    v.widgets.inactive.corner_radius = egui::CornerRadius::same(5);
    v.widgets.hovered.corner_radius = egui::CornerRadius::same(5);
    v
}

fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(if ui.visuals().dark_mode {
            Color32::from_rgb(30, 40, 46)
        } else {
            Color32::WHITE
        })
        .stroke(egui::Stroke::new(
            1.0_f32,
            if ui.visuals().dark_mode {
                Color32::from_gray(60)
            } else {
                Color32::from_rgb(222, 230, 226)
            },
        ))
        .corner_radius(9)
        .inner_margin(16)
        .show(ui, |ui| {
            ui.set_min_width((ui.available_width() - 2.0).max(0.0));
            add(ui);
        });
}

fn metric(ui: &mut egui::Ui, label: &str, value: &str, description: &str) {
    card(ui, |ui| {
        ui.label(RichText::new(label).size(10.5).color(MUTED));
        ui.add_space(5.0);
        ui.label(RichText::new(value).size(29.0).strong());
        ui.label(RichText::new(description).size(11.0).color(MUTED));
    });
}

fn empty(ui: &mut egui::Ui, title: &str, text: &str) {
    ui.add_space(30.0);
    ui.heading(title);
    ui.add_space(10.0);
    ui.label(RichText::new(text).color(MUTED));
}

fn activity_label(project: &Project, days: u32) -> String {
    if !project.source.measured {
        return "Не проверена".into();
    }
    if !project.source.complete {
        return "Проверена частично".into();
    }
    match project.source.last_modified.max(project.git_activity) {
        Some(at) => {
            let age = now().saturating_sub(at).max(0) / 86400;
            if age == 0 {
                "Изменялся сегодня".into()
            } else if age >= days as i64 {
                format!("Без изменений {age} дн.")
            } else {
                format!("Изменялся {age} дн. назад")
            }
        }
        None => "Неизвестно".into(),
    }
}

fn is_old(project: &Project, days: u32) -> bool {
    project.source.complete
        && project
            .source
            .last_modified
            .max(project.git_activity)
            .is_some_and(|at| now().saturating_sub(at) >= days as i64 * 86400)
}

fn display_path(path: &std::path::Path) -> String {
    path.display()
        .to_string()
        .trim_start_matches(r"\\?\")
        .replace('/', "\\")
}

fn measurement_status(ui: &mut egui::Ui, measurement: &Measurement) {
    if !measurement.measured {
        return;
    }
    ui.label(
        RichText::new(format!(
            "Файлов: {} · {}",
            measurement.files,
            if measurement.complete {
                "полный проход"
            } else {
                "частичные данные"
            }
        ))
        .size(11.0)
        .color(if measurement.complete { MUTED } else { AMBER }),
    );
    if measurement.errors > 0 || measurement.skipped > 0 {
        ui.label(
            RichText::new(format!(
                "Пропущено: {} · ошибок доступа: {}",
                measurement.skipped, measurement.errors
            ))
            .small()
            .color(AMBER),
        );
    }
}

pub fn run() {
    let mut directory = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("pbcleaner");
    let mut root = None;
    let mut scan = false;
    let mut headless = false;
    let mut use_glow = true;
    let mut accessibility = true;
    let mut report_path = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--data-dir") => {
                if let Some(value) = args.next() {
                    directory = PathBuf::from(value);
                }
            }
            Some("--root") => root = args.next().map(PathBuf::from),
            Some("--scan") => scan = true,
            Some("--inventory") => headless = true,
            Some("--glow") => use_glow = true,
            Some("--wgpu") => use_glow = false,
            Some("--no-accesskit") => accessibility = false,
            Some("--report") => report_path = args.next().map(PathBuf::from),
            _ => {}
        }
    }
    if let Some(path) = root.as_mut()
        && !path.is_absolute()
    {
        *path = std::env::current_dir().unwrap_or_default().join(&*path);
    }
    if headless {
        let Some(root) = root else {
            std::process::exit(2);
        };
        let report = scanner::scan(
            &Settings {
                roots: vec![root],
                ..Default::default()
            },
            Arc::new(AtomicBool::new(false)),
            None,
        );
        let Some(path) = report_path else {
            std::process::exit(2);
        };
        let output = serde_json::to_vec_pretty(&report).expect("serialize inventory");
        if platform::atomic_write(&path, &output).is_err() {
            std::process::exit(1);
        }
        return;
    }
    let panic_directory = directory.clone();
    std::panic::set_hook(Box::new(move |info| {
        let _ = std::fs::create_dir_all(&panic_directory);
        let _ = std::fs::write(panic_directory.join("last-error.log"), info.to_string());
    }));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 840.0])
            .with_min_inner_size([1000.0, 650.0])
            .with_app_id("pbcleaner"),
        renderer: if use_glow {
            eframe::Renderer::Glow
        } else {
            eframe::Renderer::Wgpu
        },
        ..Default::default()
    };
    if let Err(error) = eframe::run_native(
        "pbcleaner",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(cc, directory, root, scan, accessibility)))),
    ) {
        rfd::MessageDialog::new()
            .set_title("pbcleaner — ошибка запуска")
            .set_description(error.to_string())
            .set_level(rfd::MessageLevel::Error)
            .show();
    }
}

fn startup_trace(directory: &std::path::Path, state: &str) {
    let _ = std::fs::create_dir_all(directory);
    let _ = std::fs::write(directory.join("startup.log"), state);
}
