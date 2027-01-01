# Происхождение правил инвентаризации 0.1.0

Адаптеры основаны на просмотренных исходниках из пользовательской подборки. Ссылки закреплены за коммитами, а не изменяемой веткой. Каталог реализован в [catalog.rs](../src/catalog.rs), сведение ресурсов и связей — в [scanner.rs](../src/scanner.rs). У каждой находки есть `source_url`, доступный из карточки интерфейса.

| Источник и просмотренная версия | Что используется |
| --- | --- |
| [Kondo `1d351ca`](https://github.com/tbillington/kondo/blob/1d351ca80b3d3adfad9bbe7db872c27359190210/kondo-lib/src/lib.rs) | Манифесты как маркеры экосистемы, раздельный объём артефактов и остальных файлов, сопоставления Cargo / Node / Gradle |
| [CleanSys: build_artifacts `e9a8214`](https://github.com/sorinirimies/cleansys/blob/e9a8214779d4dd019cc0c2142d08842e58d68ebb/crates/cleansys-core/src/engine/builtin/build_artifacts.toml) | Пары «маркеры проекта → output», JS framework caches, различение build outputs и устанавливаемых окружений |
| [CleanSys: developer](https://github.com/sorinirimies/cleansys/blob/e9a8214779d4dd019cc0c2142d08842e58d68ebb/crates/cleansys-core/src/engine/builtin/developer.toml) и [developer_extra](https://github.com/sorinirimies/cleansys/blob/e9a8214779d4dd019cc0c2142d08842e58d68ebb/crates/cleansys-core/src/engine/builtin/developer_extra.toml) | Cargo, Gradle, wrapper, Yarn, pnpm, uv; переменные окружения и общий Cargo target |
| [CleanSys: ai_llm](https://github.com/sorinirimies/cleansys/blob/e9a8214779d4dd019cc0c2142d08842e58d68ebb/crates/cleansys-core/src/engine/builtin/ai_llm.toml) | Различение временных данных, устанавливаемых пакетов, моделей и невосстановимой истории; Codex tmp показывается с неизвестной восстановимостью |
| [purgeit: Python `cf10dd1`](https://github.com/nandan-varma/purgeit/blob/cf10dd17db5fade48014992ee1d48c753fa65550/src/rules/catalog/python.ts) | Внутренний маркер `pyvenv.cfg` для `.venv`/`venv`; bytecode, pytest, mypy и ruff |
| [purgeit: project](https://github.com/nandan-varma/purgeit/blob/cf10dd17db5fade48014992ee1d48c753fa65550/src/scan/project.ts) и [activity](https://github.com/nandan-varma/purgeit/blob/cf10dd17db5fade48014992ee1d48c753fa65550/src/fs/activity.ts) | Владение через проектные границы, `.git` как файл у worktree, HEAD reflog как отдельный сигнал; ошибка чтения означает неизвестность |
| [agent-gc William Jeong `47703da`](https://github.com/williamjeong2/agent-gc/blob/47703da3be3f3915e5aa920d3ab2eac4a2d0f13e/src/scanner.rs) | Дополнительные сигналы для проверки: базы данных, ключи, `.env`, secrets; различение окружений и build cache |
| [agent_gc: worktrees `a96990c`](https://github.com/Dimitreee/agent_gc/blob/a96990c934ba30b727dd8ae7e6dc665f07aef367/crates/core/src/worktrees.rs) и [build_cache](https://github.com/Dimitreee/agent_gc/blob/a96990c934ba30b727dd8ae7e6dc665f07aef367/crates/core/src/gc/heaps/build_cache.rs) | Раздельные common dir / checkout и принцип «неизвестно — не бесхозно». Привязка по агентским сессиям в pbcleaner пока не реализуется |
| [Kudu Windows apps `29f2d67`](https://github.com/AdventDevInc/kudu/blob/29f2d674d887d058457def55bf7a6d7d8245ab28/rules/win32/apps.json) и [границы кэшей](https://github.com/AdventDevInc/kudu/blob/29f2d674d887d058457def55bf7a6d7d8245ab28/rules/WINDOWS_APP_CACHE_SAFETY.md) | Точные Windows-пути npm/pip и Codex/Claude/Cursor; отделение Chromium cache leaves от аккаунтов, IndexedDB, Local Storage и сессий |

У перечисленных проектов проверены MIT notices; они сохранены в [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md). Использованы данные правил и идеи, реализация сканера собственная. Код удаления не переносился. [BleachBit claude.xml](https://github.com/bleachbit/bleachbit/blob/61c139c570f1716c53f775f931fbc77076824b0c/cleaners/claude.xml) просмотрен для сравнения категорий; GPL-код и XML-определения не включены.

Статические связи дополнительно сверены с первичными форматами: [Cargo path dependencies](https://doc.rust-lang.org/cargo/reference/specifying-dependencies.html#specifying-path-dependencies), [Cargo workspaces](https://doc.rust-lang.org/cargo/reference/workspaces.html) и [npm workspaces](https://docs.npmjs.com/cli/v11/using-npm/workspaces/). Произвольные поля `metadata` не интерпретируются как зависимости.

## Осознанные отличия

- Upstream-метки `safe` не превращаются в разрешение на удаление. В этой версии вообще нет destructive backend. Установленные зависимости, общие кэши, результаты сборки и неизвестные данные имеют разные последствия.
- Общие имена `build`, `target`, `dist`, `.cache` не признаются мусором сами по себе. Для поддержанных outputs нужен маркер экосистемы; `dist` и другие пользовательские результаты не включены в автоматическое распознавание outputs.
- Не переносится «весь профиль AI-инструмента» или очистка истории/памяти. Для AI-кэшей включаются только точные пути, каждый отдельно и по выбору пользователя.
- Совпадение экосистемы больше не создаёт связь. Для Cargo/npm/Gradle/Python сопоставляются конкретные пакеты и структура хранилища; pnpm storeDir, установленные ссылки и ручные связи имеют отдельные доказательства. Наличие пакета не доказывает недавнее использование, полноту offline или отсутствие других потребителей.
- Cargo workspace, статические path/file/link-зависимости и конфигурационный target-dir дополняют upstream-каталог по форматам манифестов. Динамические Gradle scripts не выполняются. Полный граф внешних зависимостей и живых AI-сессий пока неизвестен.
- Группировка по Git common dir не стирает отдельные рабочие копии: они остаются отдельными строками с явной связью.
- Сигналы критичности — основания для просмотра, а не оценка ценности содержимого. Например, `.db` внутри пакета может быть тестовой фикстурой, но это всё равно видно в карточке. Содержимое файла не читается.

Проверки адаптаций находятся в [inventory.rs](../tests/inventory.rs): положительные и отрицательные маркеры, workspaces, hard links, worktree common dir, границы области, отмена, защита, AI-профили и Windows junction.

## Расширенный read-only этап

Повторно изучены [CleanSys walk.rs](https://github.com/sorinirimies/cleansys/blob/e9a8214779d4dd019cc0c2142d08842e58d68ebb/crates/cleansys-core/src/engine/walk.rs), [purgeit project.ts](https://github.com/nandan-varma/purgeit/blob/cf10dd17db5fade48014992ee1d48c753fa65550/src/scan/project.ts), [agent_gc artifacts.rs](https://github.com/Dimitreee/agent_gc/blob/a96990c934ba30b727dd8ae7e6dc665f07aef367/crates/core/src/artifacts.rs) и worktrees.rs. От purgeit сохранено разделение логического репозитория и checkout; от agent_gc — неизвестность при неполных данных. Ограничения глубины этих проектов сознательно не перенесены: пользователь выбирает диск, обход идёт до конца с физическими ID и видимыми пропусками.

Форматы связей дополнительно сверены с первичными источниками: [pnpm workspaces](https://pnpm.io/workspaces), [Gradle dependency caching](https://docs.gradle.org/current/userguide/dependency_caching.html), [uv cache](https://docs.astral.sh/uv/concepts/cache/), [git status](https://git-scm.com/docs/git-status), [Windows FILE_ID_INFO](https://learn.microsoft.com/windows/win32/api/winbase/ns-winbase-file_id_info). Проектные scripts и штатные команды очистки не запускаются. Подробная матрица доказательств — [STAGE2.md](STAGE2.md).

При полном обходе дополнительно применены точные upstream пути `~/.bun/install/cache` и `${GOPATH:-~/go}/pkg/mod/cache` из developer.toml / Kudu. Содержимое install/cache и вложенных node_modules не становится самостоятельными проектами. Весь Go pkg/mod не объявляется кэшем загрузок: его служебное дерево исключается из поиска проектов, измеряется точный cache leaf.

## Этап решений и рекомендаций

Повторно изучены закреплённые project.ts purgeit, lib.rs Kondo и worktrees.rs agent_gc: наследование проектных границ, исключение установленных деревьев из поиска проектов, неизвестное Git-состояние и read-only Git без optional locks. Для Cargo workspace inheritance и Gradle aliases/bundles использованы первичные форматы: [Cargo](https://doc.rust-lang.org/cargo/reference/specifying-dependencies.html#inheriting-a-dependency-from-a-workspace), [Gradle](https://docs.gradle.org/current/userguide/version_catalogs.html). Read-only наблюдение процессов использует OSS [sysinfo 0.40.5](https://github.com/GuillaumeGomez/sysinfo/tree/e416a0ee7009dee5d6f67f77c2ae4eda21c0a1b0); командные строки не сохраняются. Границы и конкретные доказательства описаны в [STAGE3.md](STAGE3.md).
