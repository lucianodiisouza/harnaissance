# Web design system

The web front (`web/`) is plain React + plain CSS. No UI library, no Tailwind. Everything visual comes from two places:

- **Tokens**: `web/src/ui/tokens.css`, CSS custom properties for colour, type, spacing, radius, shadow, motion and layers.
- **Components**: `web/src/ui/`, one `.tsx` with its `.css` next to it, exported from `web/src/ui/index.ts`.

Screens (`Board.tsx`, `TaskPanel.tsx`, `Chat.tsx`, …) are built from those components. A screen's own `.css` (next to it) holds only layout and the few per-screen tweaks. `web/src/styles.css` holds the reset, base element styles, a handful of utilities and the app shell (sidebar, main, page head).

## CSS order

`main.tsx` imports, in this order: `ui/tokens.css` → `styles.css` → `ui` (the barrel; its export order is the component CSS order) → `App` (which pulls every screen and its CSS). So a screen rule beats a component rule of the same specificity. Keep it that way: tweak a component for one screen from that screen's CSS with a `className`, never by editing the component for one use.

## Tokens

Use a token for every colour, size and duration. A raw number in CSS is a smell unless it is a one-off layout dimension (a column width, a grid template).

| Group | Tokens | Notes |
| --- | --- | --- |
| Colour | Ground: `--bg --side --surface --surface-2 --col --fill --fill-strong --scrim`. Text: `--text --text-soft --muted --subtle --faint`. Lines: `--border --border-strong --divider --focus --ring`. Accent: `--accent --accent-fg --accent-soft --accent-bg(-strong) --accent-border --primary-bg --primary-fg`. Status: `--ok --info --warn --bad` with `-bg -border` (and `-tint`/`-soft` where they exist). `--shadow-color`. | Defined three times: dark (default), `[data-theme="light"]`, and light under `prefers-color-scheme` when the theme is "system". Add a colour to all three. |
| Type | `--sans` (Geist, UI) `--mono` (Geist Mono, data: ids, numbers, paths, code) | |
| Size | `--text-3xs` 11 · `2xs` 11.5 · `xs` 12 · `sm` 12.5 · `md` 13 · `base` 13.5 · `body` 14 · `body-lg` 14.5 · `lg` 15 · `xl` 16 · `2xl` 17 · `3xl` 18 · `4xl` 20 · `5xl` 22 · `6xl` 26 | Body text is `--text-body`; small meta is `--text-xs`/`--text-sm`. |
| Weight | `--weight-regular` 400 · `medium` 500 · `semibold` 600 · `bold` 700 | |
| Spacing | `--sp-2 4 6 8 10 12 14 16 18 20 24 28 32 40` (px) | The name is the pixel value. |
| Radius | `--radius-xs` 6 · `sm` 8 · `row` 9 · `button` 10 · `input` 12 · `lg` 14 · `card` 16 · `modal` 18 · `chip` 999 | Values are what the app already used (buttons 10, cards 16, modal 18), kept so nothing moved. Change a role's value here, once, if the look should change. |
| Shadow | `--shadow-modal --shadow-toast --shadow-focus --shadow-inset` | |
| Motion | `--dur-fast` .1s · `base` .12s · `slow` .16s · `slower` .18s · `caret` · `typing` · `pulse`, `--ease-out` | Animations respect `prefers-reduced-motion`. |
| Layers | `--z-overlay` 20 (scrim, drawer, modal) · `--z-toast` 30 | |
| Touch | `--touch` 44px | Minimum hit size for anything tappable on a phone. |

## Components

| Component | Use it for |
| --- | --- |
| `Button` (`primary`, `ghost`, `danger`, `ghost-danger`, `danger-solid`, `icon`, `sm`), `CloseButton`, `Actions` | Every button. `Actions` is the row of buttons at the end of a form or card (`start` to left-align). Never a bare `<button>` with ad-hoc styles. |
| `ConfirmButton` | A destructive action. First click arms it, second confirms. Never `window.confirm`. |
| `Pill` (tones `ok bad info warn accent neutral ghost`, `outline`, `compact`, `pulse`) | A status: column, run state, autopilot. |
| `Chip` | A small fact or a tool name (`muted`, size `md`); `.chips` wraps a row of them. |
| `Tag` | A label in a card: project, role. |
| `Badge` | A count next to a nav item (`live` while something runs). |
| `Dot`, `Pulse` | The coloured dot of a status; `Pulse` while it is live. |
| `Card`, `Metrics`/`Metric` | A boxed section; a row of number cards. |
| `Form`, `FormSep`, `Field` (label, `optional`, `hint`, `error`), `FieldError`, `Input`, `Textarea` (`code`), `MoneyInput` (`prefix`/`unit`) | Every form. A field always has a label. Errors go under the field or the form, never in an alert. |
| `Choice`, `ChoicePill` | Picking one of a few options (theme, agent, role). Never a native `<select>`. |
| `Modal` (`wide`), `Drawer` | Dialogs (Escape and outside click close) and the card side panel (a bottom sheet on a phone). |
| `List` (`menu` / `divided`), `Row`, `ListEmpty`, `LinkRow` | A pickable list of rows (project picker), a plain divided list, a link to another card. |
| `Tabs` (`pill` page nav, `line` drawer tabs, `chips` board column switch on a phone) | Switching between views. |
| `Toast` (`ok`) | A short confirmation after an action. |
| `Empty`, `EmptyState` | Nothing to show yet: a muted card, or a centred title + action. |
| `BackLink` | "← Back" on a phone (hidden on desktop). |
| `CodeBlock`, `ErrorBlock` (`boxed`) | Preformatted text (toml, logs); a list of errors. |
| `Thread`, `Message`, `MessageHead`, `Kind`, `Bubble` (`who`, `working`, `streaming`), `Typing`, `Verdict`, `Comments`, `SystemNote`, `BoardActions` | Conversations: the card drawer and project chat. |
| `Composer`, `ComposerClosed` | The text box at the bottom of a conversation. Presentational; the screen owns sending. |

## Rules

- No native `<select>`, `confirm()` or `alert()`.
- 44px touch targets on a phone; the phone layout starts below 760px.
- Both themes: check dark and light (and system) after any visual change.
- New look → new token or component variant first, then use it. Don't fork a component's CSS inside a screen beyond a size or spacing tweak.

## Kept as they were

The design-system pass was a refactor: every screen renders pixel-identical, in both themes, desktop and phone. A few existing oddities were kept on purpose and are worth fixing separately:

- Run page: the "← Back" link is hidden on desktop, and on a phone it renders as a 36px box with a 26px glyph (it shares the chat's back style).
- Run page: the attempts column wears the board column's look (`--col` background) and is hidden on a phone.
- Changes tab: the diff stat sits on a metric-card look.
- Choice options only get their light-theme look inside a form.
