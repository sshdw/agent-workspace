# Design system

- Status: draft, Stage 0 Wave 3
- Owner: Frontend contract owner
- Revision: 1
- Date: 2026-11-28
- Requirements: [Concept §§35, 38–44](../../AGENT-WORKSPACE-CONCEPT.md), [Human UI](UI-UX-SPEC.md)
- Depends on: [interaction states](INTERACTION-STATES.md), [component map](COMPONENT-MAP.md), [visual acceptance criteria](VISUAL-ACCEPTANCE-CRITERIA.md)

## Visual direction

A flat, grid-based operations workspace with compact rows, restrained dividers and local emphasis. The persistent navigation carries workspace, project and module context. Main headings describe the current task. A blue selection surface and a thin leading marker tie a selected row to its detail. A status symbol and text accompany semantic color. Preserve white space between groups and use visible borders for operating controls and significant boundaries.

Use system UI typography, with Segoe UI as the Windows specimen, and a native monospace stack for IDs, hashes and timestamps. The UI loads fonts locally through system fallbacks. Use tabular figures for comparisons. Titles start at 32/38 px wide and 26/32 px compact. Section headings use 20/26 px, body and forms 16/24 px, dense labels and table rows 14/20 px, and metadata 12/18 px. Keep meaningful body and form text at 16 px. Use 600 for headings and labels, 400 for body, and 700 sparingly for urgent emphasis.

## Semantic tokens

| Role | Light | Dark | Use |
| --- | --- | --- | --- |
| Canvas | `#F8F9FC` | `#131D2B` | Page background |
| Shell | `#F1F4FA` | `#101722` | Navigation and scope header |
| Surface | `#FFFFFF` | `#182435` | Tables, panels, menus and forms |
| Text | `#162237` | `#F1F5FC` | Titles and primary text |
| Muted text | `#46566F` | `#BCC9DC` | Secondary text |
| Quiet text | `#56647B` | `#A7B6CB` | Time, labels and guidance |
| Rule | `#DFE4ED` | `#354258` | Decorative content dividers |
| Control border | `#77839A` | `#78889E` | Required input and secondary button boundary |
| Accent and focus | `#204EB3` | `#A8C0FF` | Link, focus ring and selected row marker |
| On accent | `#FFFFFF` | `#172743` | Text and icon inside primary actions |
| Selected | `#E7EEFF` | `#253A5B` | Selected row and keyboard cursor backdrop |
| Confirmed foreground/background | `#1A644D` / `#E6F6EE` | `#9BE4C2` / `#1D4036` | Verified, ready, live |
| Caution foreground/background | `#795009` / `#FFF2D6` | `#FFD68A` / `#49381E` | Held, partial, queued, stale, reconciling |
| Critical foreground/background | `#992D3E` / `#FBECEF` | `#FFA9B6` / `#4A2832` | Blocked, exhausted, destructive effect, failed |
| Neutral foreground/background | `#46566F` / `#EEF1F6` | `#C8D2E2` / `#29374A` | Unknown, unavailable, unsupported, inactive |
| Informative foreground/background | `#204EB3` / `#E7EEFF` | `#A8C0FF` / `#253A5B` | Working, requested, awaiting review |

Respect system light/dark on initial visit. Provide System, Light and Dark choices in account appearance with local nonsecret persistence. Maintain a 2 px focus outline with a 2 px offset and a contrasting surface gap around filled controls. Use system colors in forced-colors mode. Color differences are supplementary. Use a check enclosed in a circle for confirmed, triangle for caution, diamond/exclamation for critical, question mark for unknown, and directional or progress icon for information where they help recognition. Use visible words and accessible names throughout. A destructive filled action pairs Critical foreground with On accent in light mode and Critical foreground with On accent in dark mode.

## Composition and response

- Spacing scale 4, 8, 12, 16, 20, 24, 32, 40 and 48 px. Use 6–10 px radii on fields and panels and a full radius only for small status pills. Give static panes and tables no shadow. A floating modal or menu may use a subtle shadow and visible boundary.
- At 1280 px and wider, use a 224 px navigation rail, flexible primary view and an optional 360–384 px detail pane. Give the primary view at least 560 px when using the pane. At 768–1279 px, keep the primary view fluid, use a collapsible navigation drawer and route detailed content to a full view. Below 768 px, use a single content column with 16 px side margins and a labeled navigation trigger.
- Maintain a minimum 44 × 44 CSS px hit area for interactive controls under all modes. Separate adjacent targets by at least 8 px when practical, especially icon-only actions. Compact status text is static. Allow long names and user content to wrap. IDs can visually truncate when the full value is accessible and copyable. Switch tables to labeled stacked rows when a meaningful table cannot fit, while preserving reading order and scope.
- Use inline feedback and persistent banners for durable blockers. Reserve toasts for nonessential confirmations with an in-context receipt. Status changes appear immediately and may animate opacity for 120–180 ms. Drawer transitions use opacity/translation for up to 180 ms. With reduced motion use a static transition and progress text. Motion never delays input, changes order or hides a focus target.
- Use familiar single-stroke icons with 16–20 px optical size, named controls and hidden duplicate decoration. Keep semantics and layout during zoom, forced colors and text spacing changes. Follow the [acceptance thresholds](VISUAL-ACCEPTANCE-CRITERIA.md).

## Design references and adaptation

- UI/UX Pro Max design-system query used “operations console workspace coordination dashboard” with density 8 and motion 2 on 2026-11-28. Minimalism & Swiss Style supplied the flat high-contrast grid direction for an operations application. Targeted UX queries covered minimum focus visibility and keyboard navigation. Tokens, screen composition, interface illustrations and prose were authored for Agent Workspace. The skill was used as a design lens and supplies no project dependencies or vendored assets.
- Vercel Labs Web Interface Guidelines, `command.md` at commit `4ecfb9fb8d1d3b7009674869b3aaee2f904042e1`, was verified on 2026-11-28 against the current raw file. Its MIT license was read at that revision. Adapted principles cover visible focus, named controls, input and status feedback, consistent responsive navigation, tabular numbers, and reduced motion. [Pinned document](https://github.com/vercel-labs/web-interface-guidelines/blob/4ecfb9fb8d1d3b7009674869b3aaee2f904042e1/command.md) · [Pinned license](https://github.com/vercel-labs/web-interface-guidelines/blob/4ecfb9fb8d1d3b7009674869b3aaee2f904042e1/LICENSE)
- The accessibility baseline is the W3C Recommendation dated 2024-12-12. The W3C ARIA Authoring Practices guidance informs interactive tab and modal semantics. [WCAG 2.2](https://www.w3.org/TR/2024/REC-WCAG22-20241212/) · [Tabs pattern](https://www.w3.org/WAI/ARIA/apg/patterns/tabs/) · [Modal dialog pattern](https://www.w3.org/WAI/ARIA/apg/patterns/dialog-modal/)

[Design mockups](mockups/README.md) · [Wireframes](wireframes/README.md)
