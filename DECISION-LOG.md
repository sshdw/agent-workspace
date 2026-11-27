# Decision Log — Agent Workspace

Status: `approved` (owner interview decisions before Stage 0)  
Date: 2026-11-27  
Canonical spec: `AGENT-WORKSPACE-CONCEPT.md` (Редакция 2)

> Примечание: это первичный журнал решений, принятых владельцем по итогам интервью перед запуском Stage 0 в Codex. На Stage 0, при развёртывании структуры `/docs/` согласно `AGENT-WORKSPACE-CONCEPT.md` §46, этот файл может быть перенесён или проиндексирован в `docs/00-governance/DECISION-LOG.md` с сохранением всех ID. Неутверждённые `TBD` и конкретный выбор библиотек/зависимостей здесь не закрываются без отдельного исследования и ADR.

---

## Принятые решения (Owner Interview — 2026-11-27)

### DEC-001 — Топология развёртывания первого релиза (`TBD-03` baseline)
- **Статус:** `approved` (верхнеуровневое направление; детали install/runbook и threat model — на Stage 0)
- **Решение:** Базовая модель развёртывания для первого production-релиза — **Self-hosted Team Hub** (Docker / серверный процесс на одном VPS или в Tailscale-сети команды) + **локальные CLI / MCP / Runner** на машинах участников.
- **Отклонённые альтернативы:** Cloud Multi-tenant SaaS с первого релиза; Local-first на машине одного разработчика с туннелем / Git-sync.
- **Следствия:** В модели данных сохраняется `workspace_id` для изоляции и будущего расширения, но инфраструктура первого релиза проектируется под self-hosted команду без SaaS-биллинга.

### DEC-002 — Объём первого production-релиза (`TBD-15` scope policy)
- **Статус:** `approved`
- **Решение:** Строго придерживаться полного обязательного scope §44 `AGENT-WORKSPACE-CONCEPT.md` без урезаний (включая Usage/Quota Management с проверенным провайдерским источником и Human UI в рамках v1.0), даже если это увеличит длительность этапов Stage 0–10.
- **Отклонённые альтернативы:** Промежуточный урезанный релиз с вынесением квот, UI или части Knowledge-типов в v1.1.
- **Следствия:** Dogfooding внутри команды можно начинать по мере готовности вертикальных срезов (§45), но финальный release gate v1.0 остаётся полным по §44 (включая E2E-01..E25).

### DEC-003 — Пилотные клиенты и приоритет Stage 0 Quota PoC (`TBD-06` target)
- **Статус:** `approved` (целевой вектор; фактическая поддержка квот подлежит проверке на Stage 0)
- **Решение:** Пилотная связка двух независимых harness для E2E-01 и dogfooding — **Codex + Antigravity**, а также универсальные MCP/CLI-клиенты для любых кастомных агентов. На Stage 0 в обязательном порядке исследуются официальные/документированные источники телеметрии квот без reverse engineering или обхода защит (§33).
- **Следствия:** Статус поддержки конкретных окон (5-hour / weekly) у Codex, Antigravity и других провайдеров остаётся `RESEARCH REQUIRED` до завершения Stage 0 Quota PoC.

### DEC-004 — Форм-фактор Human UI (`TBD-12` baseline)
- **Статус:** `approved` (дизайн-система, экраны и UX-спецификация — на Stage 0)
- **Решение:** Human UI для первого релиза — **Web-приложение (SPA)**, раздаваемое самим Hub или рядом по HTTPS, доступное участникам с любой ОС без установки отдельного desktop-клиента.
- **Отклонённые альтернативы:** Отдельное Desktop-приложение (Tauri/Electron) в v1.0; обязательный TUI в терминале в рамках v1.0.

### DEC-005 — Локальный контур: CLI, MCP и опциональный Local Runner (`TBD-07` baseline)
- **Статус:** `approved` (контракты, capabilities и границы платформ — на Stage 0)
- **Решение:** Единый кроссплатформенный **CLI + MCP stdio + лёгкий опциональный Local Runner**.
  - Local Runner должен поддерживать: автоматический heartbeat, сохранение checkpoints и Git patches, восстановление соединения (reconnect), сбор доступной телеметрии и lifecycle management для поддерживаемых CLI-процессов.
  - Подключение агентов **без Runner** (напрямую через API/MCP/CLI) обязательно поддерживается.
  - Полноценный OS-sandbox и обязательная контейнеризация **не входят** в scope v1.0.
  - Строго различаются `advisory` scope и `enforced` scope: capability `scope.enforce` разрешено объявлять только при наличии проверенного механизма принудительного ограничения.
  - Архитектура должна позволять добавить полноценный `Managed Runner` (с изоляцией/enforcement) в будущем без переписывания ядра.

### DEC-006 — Базовый технологический стек (`TBD-01` language/runtime level)
- **Статус:** `approved` (на уровне языков/компонентов; конкретные крейты, библиотеки, версии и package managers выбираются и проверяются Codex на Stage 0)
- **Решение:**
  - **Hub backend, CLI, MCP-сервер и Local Runner:** **Rust** (единые нативные бинарники для Windows/Linux/macOS и серверный бинарник/контейнер Hub).
  - **Human UI (Web SPA):** **React + TypeScript**.
- **Отклонённые альтернативы:** TypeScript Fullstack (Node.js/Bun); Go + React/TS; Python + React/TS.

### DEC-007 — Хранение данных, артефактов и событий (`TBD-02` baseline)
- **Статус:** `approved` (на уровне базовых технологий; DDL, конкретная схема outbox и S3-адаптер — на Stage 0)
- **Решение:**
  - **Основная БД и transactional outbox:** **PostgreSQL** (ACID-транзакции, атомарные claims/leases/fencing, фоновые jobs, `LISTEN/NOTIFY` как ускорение поверх durable outbox).
  - **Хранилище артефактов:** **Local FS** с content-addressed организацией и проверкой целостности, за абстракцией хранилища с возможностью подключения S3-compatible backend в будущем.
- **Отклонённые альтернативы:** SQLite; отдельный брокер событий (Redis/NATS) и обязательный MinIO/S3 в v1.0.

### DEC-008 — Аутентификация людей и агентов (`TBD-04` baseline)
- **Статус:** `approved` (детальная ролевая матрица, CSRF/cookie policy, threat model — на Stage 0)
- **Решение:**
  - **Люди:** встроенные аккаунты Hub (invite-регистрация + `HttpOnly` web-сессии) с опциональным подключением OIDC / GitHub OAuth.
  - **CLI / Runner / Агенты:** отдельные **scoped API-токены** (хранение хешей в БД, мгновенный отзыв, привязка к human owner / service identity и scopes). Подписочные OAuth-токены внешних LLM-провайдеров в Hub не передаются и не хранятся (§5, §33).

### DEC-009 — Модель интеграции с Git (`TBD-09` baseline)
- **Статус:** `approved` (детали path normalization, worktree-команд и GitHub/GitLab API — на Stage 0)
- **Решение:** Hub **не хранит** серверные Git-клоны исходного кода (§3, §22).
  - Локальный CLI/Runner на машине участника поставляет Git-метаданные (ветка, commit SHA, working tree / dirty files), формирует recovery patches и управляет локальными `git worktree` (при наличии прав/репозитория).
  - Подтверждение PR, CI и merge на удалённом хостинге выполняется через опциональный **GitHub/GitLab API / Webhook коннектор**; при ручном добавлении ссылки без подтверждения внешней системой состояние честно маркируется как неподтверждённое (`unverified` / `reported`).

### DEC-010 — Транспорт и API-контракты (`TBD-05` baseline)
- **Статус:** `approved` (точные wire schemas, OpenAPI, MCP tools и CLI subcommands — на Stage 0)
- **Решение:**
  - **Основной машинный и UI API:** версионируемый **REST JSON API** с машиночитаемой спецификацией (OpenAPI).
  - **Realtime и доставка событий:** **SSE** (cursor / `Last-Event-ID` replay поверх durable transactional outbox).
  - **MCP:** локальный `aw mcp` (stdio-мост к Hub для IDE/CLI-клиентов) + HTTP MCP endpoint в Hub для совместимых удалённых клиентов.

### DEC-011 — Политика по умолчанию для Resource Locks и Review Gates (`TBD-09` / `TBD-11` baseline)
- **Статус:** `approved` (точные правила пересечения путей и матрица политик — на Stage 0)
- **Решение:** Гибридный дефолт:
  - **Resource Locks (§15):** пересечение `resource paths` в одном worktree/ветке блокируется (или требует явного авторизованного override с причиной в audit), а в разных worktree — создаёт warning и фиксацию логического/merge-риска без искусственной блокировки параллельной изоляции.
  - **Review Gates (§21):** review policy конфигурируется на уровне проекта/задачи (для рутинных/minor изменений допустим agent/auto review по политике, для критических изменений и решений архитектуры — обязательный human approval).

---

## Что остаётся открытым (`TBD` для Stage 0 в Codex)

Ниже перечислены вопросы, которые **запрещено** считать решёнными до завершения соответствующих исследований и контрактов на Stage 0:

- **TBD-01 (часть 2):** конкретные Rust-крейты (web framework, DB driver/ORM, MCP SDK, CLI parser, async/TLS), frontend-библиотеки, точные версии toolchain и package manager.
- **TBD-02 (часть 2):** конкретная схема БД, механизм миграций, retention outbox/DLQ, детали content-addressed FS layout.
- **TBD-03 (часть 2):** конкретная схема Docker/deployment, TLS/reverse-proxy конфигурация, разделение dev/test/staging/prod.
- **TBD-04 (часть 2):** точная матрица permissions/roles, TTL токенов, rotation/revocation, CSRF/rate-limit политика (`PERMISSIONS.md`, `THREAT-MODEL.md`).
- **TBD-05 (часть 2):** конкретные REST endpoints, error envelope, OpenAPI-схема, набор MCP tools, команды CLI, схема event envelope.
- **TBD-06:** реальная проверка официальных источников телеметрии квот (в первую очередь для Codex и Antigravity) и спецификация `USAGE-QUOTA-SPEC.md`.
- **TBD-07 (часть 2):** точный набор capability IDs, протокол Local Runner <-> Hub, поддерживаемые режимы lifecycle по ОС (Windows/Linux/macOS).
- **TBD-08:** конкретные значения lease TTL, heartbeat interval, checkpoint frequency/size limits, retry/backoff/DLQ retention.
- **TBD-09 (часть 2):** нормализация путей/glob/case-sensitivity для Windows/Linux/macOS, exact worktree workflow и GitHub/GitLab API contract.
- **TBD-10:** дефолтные пороги quota alerts, budget rules, правила детерминированного quota-aware scheduler.
- **TBD-11:** точная state machine статусов Knowledge/Decision и политика context budget / усечения.
- **TBD-12 (часть 2):** дизайн-система, информационная архитектура экранов и UX states Web SPA.
- **TBD-13:** исследование OSS reference implementations (pinned URLs, commits, лицензии, выбор лицензии самого проекта).
- **TBD-14:** целевые SLO, RPO/RTO, retention и privacy policies.
- **TBD-15 (часть 2):** окончательный список опциональных фич / SDK языков, выходящих за рамки обязательного v1.0.
