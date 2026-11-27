# HANDOFF.md — Передача проекта в Codex для Stage 0

Дата: 2026-11-27  
Подготовлено по итогам: концепт-ревью и архитектурного интервью с владельцем (`/grill-me`).  
Рабочий репозиторий: `D:\projects\ah`  
Целевой исполнитель Stage 0: **Codex** (руководствуясь `MODEL-ROUTING-AGENT.md` и `AGENTS.md`).

---

## 1. Текущее состояние `D:\projects\ah`

Репозиторий находится на этапе **подготовки к Stage 0 (Research & contracts)**. Продуктовый код ещё не начинался и **не должен начинаться** до утверждения обязательных контрактов Stage 0.

Наличие файлов в корне `D:\projects\ah`:
- `AGENT-WORKSPACE-CONCEPT.md` — каноническая продуктовая и архитектурная спецификация (Редакция 2).
- `DECISION-LOG.md` — решения владельца, зафиксированные на установочном интервью (`DEC-001` .. `DEC-011`).
- `AGENTS.md` — обязательные правила работы для всех coding agents.
- `MODEL-ROUTING-AGENT.md` — правила маршрутизации моделей и процесса для Codex (адаптировано под Agent Workspace).
- `MODEL-ROUTING-ANTIGRAVITY-AGENT.md` — аналогичный runtime guide для Google Antigravity (local-only).
- `HANDOFF.md` — этот документ.

> **Важно:** Прочие документы структуры `/docs/` (§46), конкретные библиотеки/крейты, схема БД, API, UI/UX и план задач намеренно **не создавались**, так как их исследование, проектирование и фиксация являются задачей Codex на Stage 0.

---

## 2. Что уже утверждено владельцем (`DECISION-LOG.md`)

1. **Deployment (`DEC-001`):** Self-hosted Team Hub (Docker / сервер на VPS или в Tailscale-сети команды) + локальные CLI / MCP / Runner на машинах участников.
2. **Release Scope (`DEC-002`):** Полный обязательный scope v1.0 по §44 без урезаний (включая Usage/Quota с подтверждённым провайдером и Human UI, E2E-01..E25).
3. **Пилотные клиенты (`DEC-003`):** Codex + Antigravity (+ универсальный MCP/CLI для кастомных агентов). Обязательный Stage 0 Quota PoC без reverse engineering.
4. **Human UI (`DEC-004`):** Web-приложение (SPA), раздаваемое Hub / рядом по HTTPS.
5. **Локальный контур (`DEC-005`):** Единый CLI + MCP stdio + лёгкий опциональный Local Runner (авто-heartbeat, checkpoints, Git patches, reconnect, доступная телеметрия, lifecycle поддерживаемых CLI-процессов). Работа без Runner обязательна; OS-sandbox/контейнеризация не входят в v1.0; строгое разделение `advisory` и `enforced` (`scope.enforce`), расширяемость под будущий Managed Runner.
6. **Стек (`DEC-006`):** Rust (Hub backend + CLI + MCP + Runner) + React/TypeScript (Web SPA).
7. **Storage & Events (`DEC-007`):** PostgreSQL (ACID + transactional outbox + `LISTEN/NOTIFY` + фоновые jobs) + Local FS (content-addressed артефакты за абстракцией под будущий S3).
8. **Auth (`DEC-008`):** Встроенные аккаунты Hub (invite + `HttpOnly` сессии) с опциональным OIDC/GitHub OAuth для людей + отдельные scoped API-токены для CLI/Runner/агентов (без передачи и хранения LLM OAuth-токенов в Hub).
9. **Git (`DEC-009`):** Без серверных Git-клонов в Hub. Локальный CLI/Runner читает статус, собирает патчи и управляет `git worktree`; PR/CI/merge подтверждаются через опциональный GitHub/GitLab API / Webhook (или честно помечаются `unverified`).
10. **Транспорт (`DEC-010`):** REST JSON API (OpenAPI) + SSE (`Last-Event-ID`/cursor replay поверх outbox) + локальный `aw mcp` (stdio) + HTTP MCP endpoint в Hub.
11. **Дефолтная политика (`DEC-011`):** Гибридный дефолт: пересечение `resource paths` в одном worktree/ветке блокируется (или требует explicit override с аудитом), в разных worktree — warning и логический риск; `review_policy` настраивается по проекту/задаче (для minor допустим agent/auto review, для critical/architecture — human approval).

---

## 3. Задачи Codex на Stage 0 (Research & Contracts)

Выполнить строго по требованиям `AGENT-WORKSPACE-CONCEPT.md` (§§46–52) и правилам `AGENTS.md` (без выдумок и незаявленной реализации кода):

1. **Инициализация документационной структуры (`/docs/`):**
   - Развернуть требуемую структуру из §46 (без создания пустых файлов-заглушек; создавать документы по мере наполнения реальным содержанием).
   - Перенести или связать `DECISION-LOG.md` в `docs/00-governance/DECISION-LOG.md`, завести `DOC-INDEX.md`, `OPEN-QUESTIONS.md`, `REQUIREMENT-TRACEABILITY.md`, `CHANGE-CONTROL.md`.
2. **Обязательный Quota & Integration Proof-of-Concept (`TBD-06`, `TBD-07`, §8, §35):**
   - Провести первичное исследование (по официальной документации и реальным доступным окружениям) легальных источников usage/quota telemetry и lifecycle/MCP/hooks для **Codex**, **Antigravity** и базовых открытых клиентов без reverse engineering и нарушения ToS.
   - Зафиксировать результаты в `docs/04-integrations/PROVIDER-COMPATIBILITY.md` и `USAGE-QUOTA-SPEC.md`. Если подтверждённый источник 5h/weekly окна отсутствует — явно зафиксировать ограничение / release blocker по §35 и согласовать с владельцем.
3. **OSS Reference Research (`TBD-13`, §48):**
   - Найти и проверить релевантные OSS-проекты (MCP SDK в Rust, outbox/lease patterns, task coordination/worktree tooling, auth, UI primitives).
   - Для каждого зафиксировать точный URL, commit/tag, пути, дату проверки, реальную лицензию (по LICENSE/NOTICE) и применимость в `docs/04-integrations/REFERENCE-IMPLEMENTATIONS.md`. Выбрать и согласовать лицензию самого Agent Workspace.
4. **Выбор конкретных зависимостей и Architecture ADR (`TBD-01`, `TBD-02`, `TBD-03`):**
   - Подобрать и проверить совместимость конкретных Rust-крейтов (web/HTTP, SQLx/migrations, OpenAPI, MCP, SSE, CLI, argon2/auth) и React/TS-стека (router, state/query, UI, OpenAPI codegen/client).
   - Подготовить `TECH-STACK.md`, `SYSTEM-ARCHITECTURE.md`, `MODULE-BOUNDARIES.md`, `REPOSITORY-STRUCTURE.md` и runnable spike (только как PoC при необходимости, без смешивания с продуктовым кодом до утверждения).
5. **Проектирование доменных контрактов и безопасности (`TBD-04`, `TBD-05`, `TBD-08`..`TBD-12`, `TBD-14`):**
   - `docs/03-contracts/`: `DATA-MODEL.md`, `DATABASE-SCHEMA.md`, `API-SPEC.md` (+ OpenAPI), `EVENT-SCHEMA.md`, `STATE-MACHINES.md` (точные переходы задач, leases, reviews, knowledge), `ERROR-CONTRACT.md`, `VERSIONING-COMPATIBILITY.md`.
   - `docs/04-integrations/`: `AGENT-INTEGRATION-SPEC.md`, `CAPABILITIES.md`, `MCP-TOOLS.md`, `CLI-SPEC.md`, `ADAPTER-SDK.md`, `GIT-INTEGRATION.md`.
   - `docs/05-reliability-security/`: `THREAT-MODEL.md`, `PERMISSIONS.md` (матрица ролей и ACL), `CONCURRENCY-SPEC.md` (fencing, idempotency, outbox), `RECOVERY-SPEC.md`, `STORAGE-RETENTION.md`, `BACKUP-RESTORE.md`, `PRIVACY-TELEMETRY.md`.
   - `docs/06-frontend/`: `UI-UX-SPEC.md`, `SCREENS.md`, `INTERACTION-STATES.md`, `DESIGN-SYSTEM.md`.
6. **Инженерный план и нарезка задач (`docs/07-engineering/`):**
   - Подготовить `IMPLEMENTATION-ROADMAP.md`, `TASK-REGISTRY.md`, `TEST-STRATEGY.md`, `ACCEPTANCE-CRITERIA.md` (трассировка на E2E-01..E25), `REVIEW-GATES.md` и первые `ready`-пакеты в `tasks/` по шаблону §47.
   - Обновить §6 `MODEL-ROUTING-AGENT.md` и `MODEL-ROUTING-ANTIGRAVITY-AGENT.md`, вписав фактический smart gate script, CI-проверки и точную карту `Stage/PR -> Class`.

---

## 4. Ограничения для Codex при старте

- Не начинать реализацию продуктового кода (`Stage 1+`) до согласования владельцем базовых контрактов Stage 0.
- Не закрывать оставшиеся `TBD` догадками — для каждого `TBD` либо проверенный ADR/источник, либо явный вопрос владельцу (на русском языке, по формату §1 `MODEL-ROUTING-AGENT.md`).
- Работать строго в `D:\projects\ah`; не обращаться к `D:\projects\nx` и не переносить оттуда код или специфичные правила.
