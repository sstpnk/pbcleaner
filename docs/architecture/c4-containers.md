# Контейнеры системы

Один исполняемый процесс и локальное хранение. Модули ядра, UI и адаптеры не являются отдельными сервисами.

```mermaid
C4Container
    title Container Diagram - pbcleaner
    Person(owner, "Разработчик", "Просматривает находки и подтверждает план")
    System_Boundary(product, "pbcleaner") {
        Container(desktop, "Desktop application", "Rust / eframe", "UI, сканирование, анализ и executor")
        ContainerDb(index, "Локальный индекс", "SQLite", "Снимки, связи и журнал операций")
        ContainerDb(settings, "Настройки", "TOML", "Корни, защита и бюджеты")
    }
    System_Ext(filesystem, "Локальные данные разработки", "Проекты и разрешённые кэши")
    System_Ext(platform, "Windows", "File identity и операции с корзиной")
    Rel(owner, desktop, "Просматривает и управляет", "Desktop UI")
    Rel(desktop, settings, "Читает и атомарно сохраняет", "Filesystem")
    Rel(desktop, index, "Сохраняет наблюдения и результаты", "SQLite API")
    Rel(desktop, filesystem, "Распознаёт и измеряет", "Filesystem")
    Rel(desktop, platform, "Выполняет проверенные действия", "Win32 API")
```

Конкурентные рабочие задачи находятся внутри desktop-процесса и общаются с UI через ограниченные каналы. Собственный HTTP-сервер, daemon, очередь сообщений и удалённая база не требуются. Карантин и фоновый режим относятся к будущим этапам и в стартовую схему не включены.
