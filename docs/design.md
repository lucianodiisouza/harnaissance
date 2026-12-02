# Web design system

The web front (`web/`) is React + [shadcn/ui](https://ui.shadcn.com) (Tailwind v4 + Radix). Three layers:

- **Tokens**: `web/src/ui/tokens.css`, CSS custom properties for colour (per theme), type, spacing, radius, shadow, motion and layers. shadcn's variables are defined from them.
- **shadcn primitives**: `web/src/components/ui/` (Button, Badge, Input, Textarea, Dialog, Tabs, Tooltip, Popover), styled with Tailwind utilities that read the tokens. `components.json` is set up, so `npx shadcn add <name>` drops new ones in the same place.
- **App components**: `web/src/ui/`, exported from `web/src/ui/index.ts`. Screens import only from here. Most wrap a primitive in the app's terms (`Pill`, `Chip`, `Tag`, `Modal`, `Drawer`, `Hint`, `Field`, `MoneyInput`…); the rest are the app's own pieces with plain CSS next to them (messages, lists, cards, composer, toast).

Screens (`Board.tsx`, `TaskPanel.tsx`, `Chat.tsx`, …) are built from `ui/`. A screen's own `.css` next to it holds layout and per-screen tweaks. `web/src/styles.css` holds the reset (in `@layer base`), a few text utilities and the app shell.

## Tailwind setup (`web/src/index.css`)

- **No preflight.** The app's own reset stays, so nothing outside the components renders differently.
- **Utilities only from `src/components` and `src/ui`** (`source(none)` + `@source`). Screens use plain CSS, so a screen class like `hidden` or `table` never picks up a utility by accident.
- **The theme is the tokens.** `@theme inline` maps shadcn's colour names and our scales (`text-*`, `rounded-*`, `font-*`) to the variables in `tokens.css`. There is no second set of values.
- **`dark:` variant** follows `data-theme="dark"`, or the system when no theme is picked. The tokens already switch per theme, so components rarely need it.
- **`phone:` variant** is `max-width: 760px`, the phone layout.
- **Layers**: theme < base < components < utilities < unlayered. Screen CSS and `ui/` CSS are unlayered, so a screen can adjust a primitive by passing a class (`<Pill className="col-pill">`), and its rule wins over the utilities.
- `cn()` (`src/lib/utils.ts`) is shadcn's `clsx` + `tailwind-merge`, taught our type-scale names so `text-body` isn't read as a colour.

## Tokens → shadcn

| shadcn | ours |
| --- | --- |
| `--background` / `--foreground` | `--bg` / `--text` |
| `--card`, `--popover` (+ `-foreground`) | `--surface` / `--text` |
| `--primary` / `--primary-foreground` | `--primary-bg` / `--primary-fg` |
| `--secondary` (+ `-foreground`) | `--surface-2` / `--text` |
| `bg-muted`, `bg-accent` | `--surface-2` (mapped directly; see below) |
| `--muted-foreground` | `--muted` |
| `--destructive` | `--bad` |
| `--border`, `--input` | `--border` |
| `--ring` | `--ring` |
| `--radius` | `--radius-button` |

Two shadcn names already exist here with another meaning: `--muted` is our muted *text* and `--accent` our brand colour. They keep that meaning; shadcn's muted and accent *surfaces* point at `--surface-2` in `index.css`. Our brand colour is the `brand` colour in utilities (`text-brand-fg`, `bg-brand-bg`…), and the status colours are `ok`, `info`, `warn`, `bad`.

| Group | Tokens | Notes |
| --- | --- | --- |
| Colour | Ground `--bg --side --surface --surface-2 --col --fill --fill-strong --scrim`; text `--text --text-soft --muted --subtle --faint`; lines `--border --border-strong --divider --focus --ring`; brand `--accent --accent-fg --accent-soft --accent-bg(-strong) --accent-border --primary-bg --primary-fg`; status `--ok --info --warn --bad` with `-bg -border` (and `-tint`/`-soft`); `--shadow-color` | Dark by default, `[data-theme="light"]`, and light under `prefers-color-scheme` when the theme is "system". Add a colour to all three blocks. |
| Type | `--sans` (Geist, UI), `--mono` (Geist Mono, data) | `font-sans`, `font-mono` |
| Size | `--text-3xs` 11 · `2xs` 11.5 · `xs` 12 · `sm` 12.5 · `md` 13 · `base` 13.5 · `body` 14 · `body-lg` 14.5 · `lg` 15 · `xl` 16 · `2xl` 17 · `3xl` 18 · `4xl` 20 · `5xl` 22 · `6xl` 26 | `text-*` sets only the size; give `leading-*` when it matters. |
| Weight | `--weight-regular` 400 · `medium` 500 · `semibold` 600 · `bold` 700 | `font-normal`, `font-medium`… |
| Spacing | `--sp-2 4 6 8 10 12 14 16 18 20 24 28 32 40` (px) in CSS | Utilities use a 4px step (`p-3.5` = 14px), pinned in px because the root font is 14px. |
| Radius | `--radius-xs` 6 · `sm` 8 · `row` 9 · `button` 10 · `input` 12 · `lg` 14 · `card` 16 · `modal` 18 · `chip` 999 | `rounded-button`, `rounded-chip`… |
| Shadow | `--shadow-modal --shadow-toast --shadow-focus --shadow-inset` | |
| Motion | `--dur-fast` .1s · `base` .12s · `slow` .16s · `slower` .18s · `caret` · `typing` · `pulse`, `--ease-out` | `animate-fade`, `animate-slide`, `animate-rise`; all respect reduced motion. |
| Layers | `--z-overlay` 20 · `--z-toast` 30 | |
| Touch | `--touch` 44px | The smallest tap target on a phone. |

## Components

| Use | Component | Built on |
| --- | --- | --- |
| Every button (`primary`, `ghost`, `danger`, `ghost-danger`, `danger-solid`, `icon`; `size="sm"`) | `Button`, `CloseButton`, `Actions` | shadcn Button |
| A destructive action: first click arms it, second confirms. Never `confirm()`. | `ConfirmButton` | Button |
| A status (column, run state, autopilot) | `Pill` (tones `ok bad info warn accent neutral ghost`, `outline`, `compact`, `pulse`) | shadcn Badge |
| A small fact or a tool name; a project or role label; a count in the sidebar | `Chip`, `Tag`, `Badge` | shadcn Badge |
| More about something on hover (in place of `title=`) | `Hint` | shadcn Tooltip (`TooltipProvider` in `main.tsx`) |
| Forms | `Form`, `FormSep`, `Field` (label, `optional`, `hint`, `error`), `FieldError`, `Input`, `Textarea` (`code`), `MoneyInput` (`prefix`/`unit`) | shadcn Input, Textarea |
| Picking one of a few options, all visible | `Choice`, `ChoicePill` | Button |
| Picking one of many options (an agent, an epic, a sort order, a filter) | `Picker` (`active` when it narrows something, `bare` under a field label) | shadcn Popover |
| A card's priority; an epic's cards done out of all | `Priority`, `Progress` | shadcn Badge; own CSS |
| Dialogs; the card side panel (a full screen on a phone) | `Modal` (`wide`), `Drawer` | shadcn Dialog (Escape, outside click, focus trap) |
| Switching views: a page's (`pill`, links), a panel's (`line`), the phone board's columns (`chips`) | `Tabs` | shadcn Tabs |
| A pickable list of rows; a divided list; a link to another card | `List`, `Row`, `ListEmpty`, `LinkRow` | Button (rows) |
| A boxed section; number cards | `Card`, `Metrics`, `Metric` | own CSS |
| A short confirmation | `Toast` | own CSS |
| Nothing to show yet | `Empty`, `EmptyState` | own CSS |
| Conversations | `Thread`, `Message`, `MessageHead`, `Kind`, `Bubble`, `Typing`, `Verdict`, `Comments`, `SystemNote`, `BoardActions`, `Composer`, `ComposerClosed` | own CSS; Composer uses Textarea and Button |
| Others | `BackLink`, `CodeBlock`, `ErrorBlock`, `Dot`, `Pulse` | own CSS |

shadcn **Popover** is in (`components/ui/popover.tsx`) for `Picker`. Not used yet: **Select** and **DropdownMenu**. `Choice` shows every option as a pill on purpose, so it is a radio group, not a select; `Picker` is the select for lists too long for pills. Add the others with `npx shadcn add select` (etc.) when a screen needs one, and style them with the tokens like the others.

## Rules

- No native `<select>`, `confirm()`, `alert()` or `title=` tooltips: use `Choice`/Select, `ConfirmButton`, `FieldError`/`Toast` and `Hint`.
- Every `<button>` is a `Button`. A bespoke look passes a `className` whose CSS sets what differs.
- 44px touch targets on a phone; the phone layout starts below 760px.
- Check both themes (and System) after any visual change.
- A new look is a new variant in `components/ui` or a token first, then use it. Don't fork a primitive's styles inside a screen beyond size or spacing.

## Kept as they were

The design-system work is a refactor: every screen renders pixel-identical, in both themes, desktop and phone. A few existing oddities were kept on purpose and are worth fixing separately:

- Run page: the "← Back" link is hidden on desktop, and on a phone it renders as a 36px box with a 26px glyph (it shares the chat's back style).
- Run page: the attempts column wears the board column's look (`--col` background) and is hidden on a phone.
- Changes tab: the diff stat sits on a metric-card look.
- Choice options only get their light-theme look inside a form.
