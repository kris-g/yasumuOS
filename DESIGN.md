# DESIGN.md — Obsidian Handheld Design System (yasumuOS)

## 1. Aesthetic Vision & Scope
- **Inspiration**: MinUI, Analogue Pocket / Analogue OS, Teenage Engineering hardware typography.
- **Scope**: Applies uniformly across **all three surfaces** — the **Handheld Launcher** (`src/launcher/`), the **Parent Web Portal** (`src/portal_ui.*`), and the **Documentation Website** (`docs/`). All surfaces share the exact same matte palette and rules.
- **Principles**: Radical minimalism, zero skeuomorphism, zero nested container cards, zero redundant status pills or decorative badges, zero borders/outlines, and zero drop shadows.
- **Atmosphere**: Deep matte dark obsidian bases (`#090B10` / `#0D111A`) with smooth, full-screen radial ambient gradients matching the contextual state accent. Bold sans-serif headlines paired with crisp hardware monospace.

## 2. Hard Rules & Forbidden Anti-Patterns (Never Violate)
- **Variety across the UI, strictly ONE accent color at a time**: different screens and tabs each own a distinct accent color from the palette, but **any single view/screen/tab may only display ONE accent color** across its header indicator/timer, ambient glow, top banners (`firstBootBanner`, `updateBanner`), active selection, primary buttons, toggle switches, focus rings, and progress bars — paired strictly with neutral matte surfaces (`#090B10`, `#141824`, `#1E2433`) and neutral text (`#F3F4F6`, `#9CA3AF`, `#6B7280`). Never mix accent colors within the same screen.
  - **Sole intentional warning exception**: in the Web UI, whenever the daily quota system (`quota_enabled = false`) is turned off, the top-right header displays `"Control Disabled"` in Crimson Rose (`#F43F5E`) on every tab so the parent always sees it. On the handheld launcher, display **nothing** in the top-center header when quotas are off (avoid drawing the child's attention to it).
- **NEVER use decorative status dots, indicator LEDs, pulsing circles, or visual gimmicks** anywhere in the launcher, Web UI, or docs site. Typography and color carry meaning directly without ornamental glyphs.
- **No generic icons anywhere**: do NOT use generic UI icons, emojis, or decorative pictograms (no clocks, locks, moons, gears, bells, Wi-Fi arcs, etc.) in the launcher, Web UI, or docs site. The **only** supported iconography is **hardware button glyphs** representing the physical controls of the device:
  - **Face buttons (`A`, `B`, `X`, `Y`)**: circle with centered mono letter.
  - **Shoulder buttons (`L1`, `L2`, `R1`, `R2`)**: rounded rectangle with centered mono label.
  - **System micro-buttons (`START`, `SELECT`)**: small flat disc / low-profile pill.
  - **Directional inputs**: crisp triangle-shaped arrows (`▲`, `▼`, `◄`, `►`).
  - **Hardware utility buttons**: `MENU`, `VOLUME`, `POWER`, `LID`, and `RESET` only.
- **Zero outlines / zero borders / zero drop shadows**: separation comes strictly from spacing and the 3-step flat matte surface ladder (`#090B10` → `#141824` → `#1E2433`). Never add borders, strokes, or drop shadows to cards, pills, keycaps, or floating elements.
  - **Two explicit exceptions**:
    1. Accessible keyboard `:focus` inset ring on form inputs (`box-shadow: inset 0 0 0 1.5px var(--tab-accent)`).
    2. Subtle elevation shadow on the single hero showcase screenshot (`.hero-shot`) on the documentation landing page.
- **Zero redundant information**: never repeat metadata (e.g., platform name shown multiple times) or display low-value technical noise (e.g., timezone strings) in permanent chrome.

## 3. Color Palette & Semantics
All surfaces use these exact neutral and accent tokens:
- **Canvas Matte Base / Recessed Wells**: `#090B10` / `#0D111A` (page background, form inputs, recessed rows)
- **Surface Matte**: `#141824` (blocks, cards, tab bar track — strictly neutral, matte, no borders)
- **Keycap Matte**: `#1E2433` (secondary buttons, active tab segment, hardware keycaps, suggestion pills)
- **Primary Text**: `#F3F4F6`
- **Muted / Subtitle Text**: `#9CA3AF`
- **Dim / Metadata Text**: `#6B7280`
- **State & Tab Accents**:
  - **Signal Orange** (`#FF6600`): Launcher active selection bar, daily quota lock, Web UI **Overview** tab.
  - **Amber Gold** (`#FBBF24`): Clock sync warning, active PIN tumbler, Web UI **Games** tab.
  - **Nocturne Indigo** (`#818CF8`): Bedtime lock, quiet hours, Web UI **Schedule** tab.
  - **Emerald Green** (`#10B981`): Parent portal, Home Wi-Fi connected, healthy battery, Web UI **System** tab.
  - **Crimson Rose** (`#F43F5E`): Incorrect PIN / brute-force cooldown, critical remaining time (≤5m), and the `"Control Disabled"` header warning.

## 4. Web UI & Docs Component Contract
- **Radius scale**: use only `6px` (micro tags, shoulder keycaps, thumbnails), `8px` (compact buttons, inputs, recessed rows/cells), `10px` (standard buttons, banners), `12px`/`14px` (cards, blocks, screenshots), and `999px` (pills, switches, round face buttons).
- **Button parity (`<button>` vs `<a>`)**: style buttons via shared classes (`.btn-accent`, `.btn-keycap`, `.btn-sm`, `.btn-full`) — never rely on bare `button {}` tag rules for `border-radius`, alignment, or padding so link-buttons (`Download`, `Release notes`) render identically to `<button>` elements.
- **Destructive actions**: always use neutral matte `.btn-keycap` (`#1E2433` background, `#F3F4F6` text) paired with `window.confirm(...)` — never paint destructive buttons Crimson Rose on non-critical tabs.
- **Media thumbnails & captions**:
  - Interactive media thumbnails (box art previews, screenshot gallery cards) open full-size directly on tap — do not add separate `"View ..."` text labels next to a tappable thumbnail.
  - On documentation screenshot cards, place `<figcaption>` headers at the **top** of the card so captions stay anchored cleanly above screens with dark lower margins.
- **Microcopy discipline**: keep action labels terse (1–2 words like `Download`, `Delete`, `Edit`, `Browse`), retaining the object noun only where omission would be ambiguous (e.g., `Delete Cover` inside a game row so it cannot be confused with deleting the ROM).

## 5. Embedded Typography (`assets/fonts/`)
- **Display / Headlines**: `Sans-ExtraBold.otf` (Cantarell ExtraBold, OFL) — uppercase, bold, tracked, accent-colored.
- **Body / Subtitles / Game List**: `Sans-Regular.otf` (Cantarell Regular, OFL).
- **Hardware Mono**: `Mono-Bold.otf` & `Mono-Regular.otf` (Source Code Pro, OFL) — `YASUMU` mark, remaining time, `88%` battery, hardware button glyphs, Wi-Fi credentials, and URLs.
