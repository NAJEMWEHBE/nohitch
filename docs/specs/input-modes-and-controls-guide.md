# Spec: Input Modes, Controller Auto-Detection & Controls Guide

Status: draft, Step 2 (revised after the first cold review). Decision record: `docs/adr/0007-native-input-detection-and-clean-room-prompts.md`. Terms: `GLOSSARY.md` (**Input Mode**, **Prompt Profile**, **Controls Guide**, **Keymap**, **Quick Controls Overlay**).

## Problem Statement

A player who sits down with a PS5 DualSense, a PS4 DualShock 4, an Xbox pad, or keyboard & mouse sees the title's own Xbox prompts in game and has no way, inside NoHitch, to learn what those prompts mean on the device in their hands.

Today:
- The keyboard & mouse layout is a text file read once at launch. Changing a key, a sensitivity, Invert Y or Sprint Mode means editing the file and restarting the game.
- The Control Deck's `input-mode` setting (Auto, Controller Priority, Raw Mouse Priority) is shown but not wired: the Runtime never reads it.
- Nothing tells the player which device NoHitch sees, whether a pad works before launch, or which key does what.
- The Deck offers no way to see or change which key does what, so clashes with NoHitch's own hotkeys are left to the player to find.

## Solution

NoHitch detects every pad natively, picks a **Prompt Profile** (PlayStation, Xbox, PC Keyboard & Mouse) from the last device touched, and shows controls in the two places it owns:

- **Control Deck:** a **Controls** tab with a live "Press any button to test" strip, a **Controls Guide** grouped as Movement, Camera/Aim, Actions, Menus/Map (each row shows the title's Xbox prompt beside the active binding), a PC **Keymap** editor with click-to-rebind (Primary + Secondary slots, auto-swap on clash, reserved-key protection, Reset to Defaults), and the aim settings. A compact device badge on the main Deck and a Quick Guide card point to it.
- **Runtime:** the **Quick Controls Overlay**, a read-only card opened with F1 or from the new Controls page in the F10 menu, plus an optional 2-second notice in its own bottom-right corner when the Prompt Profile changes. F10 also gains the two sensitivities, Invert Y and Input Mode.

The **Input Mode** (Auto, Controller Only, Keyboard & Mouse Only) becomes a real Runtime setting that gates every input path. Every Keymap and Input Mode change reloads live in the running Runtime.

## User Stories

### Detection and Prompt Profiles

1. As a PS5 player, I want NoHitch to recognise my DualSense the moment I plug it in, so that every guide shows PlayStation buttons without my setting anything.
2. As a PS4 player, I want my DualShock 4 treated the same as a DualSense, so that I see Cross, Circle, Square and Triangle too.
3. As an Xbox pad player, I want the Xbox Prompt Profile, so that the guides match what the title already shows.
4. As a Nintendo or generic pad owner, I want my pad shown under the Xbox Prompt Profile, so that I get a consistent layout instead of "unknown device".
5. As a player with a pad over Bluetooth, I want it detected the same as over USB, so that the connection type does not change the guide.
6. As a player who unplugs my pad mid-session, I want the guide to fall back to the next device I touch, so that it never shows a pad that is gone.
7. As a player who swaps a DualSense for an Xbox pad mid-game, I want the Prompt Profile to follow the new pad, so that the overlay matches my hands.
8. As a player who puts the pad down and grabs the mouse, I want the guide to switch to PC Keyboard & Mouse as soon as I move the mouse, click or press a bound key, so that I see my keys.
9. As a player who nudges the mouse by accident while on a pad, I want the guide not to flicker, so that a stray movement does not switch profiles.
10. As a player whose pad reports the wrong type through a translation layer, I want to lock the Prompt Profile to PlayStation, Xbox or PC, so that I always see the profile I chose.
11. As a player who locked a profile, I want to return to Auto in one click, so that live switching comes back.
12. As a player with two pads connected (for example a DualSense and an Xbox pad), I want the guide to follow the pad I pressed last, so that the right buttons show.
13. As a player using Remote Desktop, I want a plain line saying devices are not visible over Remote Desktop, so that I do not think my pad is broken.

### Input Mode

14. As a player, I want Input Mode to default to Auto with pad and keyboard & mouse both live, so that I can switch freely.
15. As a couch player, I want Controller Only, so that a cat on the keyboard or a bumped mouse never moves my character, the camera, a menu cursor or a menu selection.
16. As a desk player, I want Keyboard & Mouse Only, so that a pad left plugged in and drifting never moves the camera or a menu.
17. As a player in Controller Only or Keyboard & Mouse Only, I want F1, F9, F10, the Alt+Enter chord and the F10 menu keys to keep working, so that I can never lock myself out of NoHitch's own menus.
18. As a player who had the old Input setting saved, I want my choice carried over ("Auto (KBM + Gamepad)" stays Auto, "Controller Priority" becomes Auto, "Raw Mouse Priority" becomes Auto), so that nothing I picked becomes a stricter block I did not ask for.
19. As a player, I want to change Input Mode in the Control Deck or in F10 while playing, so that it applies without a restart.

### Controls Guide in the Control Deck

20. As a new player, I want a Controls tab in the left rail, so that I find the controls without hunting.
21. As a player, I want every action grouped as Movement, Camera/Aim, Actions and Menus/Map, so that I scan by what I want to do.
22. As a PlayStation player, I want each row to show the title's Xbox prompt beside my PlayStation button, so that I know what "press A" means on my pad.
23. As a keyboard & mouse player, I want each row to show the Xbox prompt beside my key, so that I know what "press RT" means on my mouse.
24. As a player, I want a compact live device badge on the main Deck, so that I see at a glance which device and profile NoHitch uses.
25. As a first-time player, I want a Quick Guide card introducing Controls, so that I learn the tab exists during setup.
26. As a player, I want a "Press any button to test" strip at the top of the Controls tab before I launch, so that I confirm my pad or keyboard & mouse works.
27. As a player pressing a button on the strip, I want the matching control and its row to light up, so that I see exactly which input NoHitch received.
28. As a player whose pad does not light the strip, I want a one-line hint (not detected, Remote Desktop, `SDL3.dll` missing so only Xbox pads light up, or the game is running), so that I know what to fix.
29. As a player with the game running, I want the Controls tab to show the device the Runtime is using instead of testing the pad itself, so that the Deck never fights the game for my pad.

### PC Keymap editor

30. As a keyboard & mouse player, I want a visual PC Controls Guide, so that I see my whole layout at once.
31. As a player, I want to click a slot and press a key or mouse button to bind it, so that rebinding takes one action.
32. As a player, I want a Primary and a Secondary slot per action, so that I can keep two keys for the same action.
33. As a player who picks a key already used by another action, I want the two bindings swapped and a one-line notice naming both actions, so that nothing is silently unbound.
34. As a player who tries to bind F1, F9 or F10 (or F7, F8 in diagnostics builds), I want the key refused with the reason, while Alt and Enter alone stay bindable and only the Alt+Enter chord stays NoHitch's, so that I never break NoHitch's hotkeys.
35. As a player who presses Escape while binding, I want the bind cancelled, so that I can back out.
36. As a player, I want to clear a slot, so that an action can have one key or none.
37. As a player, I want Reset to Defaults, so that I can return to the shipped layout in one click.
38. As a player, I want a **Mouse Look Sensitivity** slider for the game camera and a separate **Wheel / Stick Mouse Sensitivity** slider for the weapon wheel and for builds without native mouse look, so that each slider does exactly one real thing.
39. As a player, I want an Invert Y toggle that applies to every kind of mouse look, so that the camera moves the way I am used to.
40. As a player, I want a Sprint Mode choice (Click to sprint, Hold to sprint, Tap to sprint, Hold A to sprint), so that sprinting fits my hands and the title.
41. As a player who updates NoHitch, I want my Keymap kept, so that a new release never wipes my rebinds.
42. As a player who hand-edits my Keymap with lines of three or more keys, I want the Deck to show the first two and keep the rest as they are, so that my file is never damaged.
43. As a player whose Keymap has a broken line, I want the Deck to name the line, so that one typo is easy to fix.
44. As a player who wants keyboard camera keys, I want optional Look Up, Look Down, Look Left and Look Right rows that start unbound, so that I can add them without the defaults changing.

### Live reload

45. As a player in game, I want a rebind made in the Control Deck to work within a second, so that I can test it without restarting.
46. As a player in game, I want sensitivity, Invert Y, Menu Mouse and Sprint Mode changes to apply within a second, so that I tune by feel.
47. As a player who changes sensitivity, Invert Y or Input Mode in F10, I want the Control Deck to show the new values the next time it is in front, so that both places agree.
48. As a player whose Keymap is written while the Runtime reads it, I want the Runtime to keep its last good layout until a whole new file is there, and never drop keyboard & mouse because of a brief file lock, so that I never get a half-read or missing layout.

### Quick Controls Overlay (in game)

49. As a keyboard player, I want F1 to open and close the Quick Controls card as a peek, so that I keep moving and looking while it shows.
50. As a pad player, I want a Controls page in F10 that I can reach and read with the pad once F10 is open, so that I can check the controls without hunting for keys. (F10 itself still opens from the keyboard; a pad chord to open it is out of scope.)
51. As a player, I want the card to use the active Prompt Profile with the Xbox reference column, so that it matches the Deck.
52. As a player, I want a subtle 2-second notice in the bottom-right corner when the profile switches, so that I know the guide followed me without it covering the performance panel.
53. As a player who finds the notice distracting, I want to turn it off, so that the screen stays clean.
54. As a player, I want the Control Deck never to pop a modal or toast while the game is in front, so that nothing steals focus mid-play.

### Fallbacks, language and reach

55. As a player whose `SDL3.dll` is missing or too old to report pad types, I want pads to keep working under the Xbox profile with a plain notice in the Deck and in F10, so that the game still runs.
56. As an Arabic-speaking player, I want every Controls string in the Control Deck translated and laid out right to left, so that the tab reads naturally.
57. As a translator, I want every Deck string in i18n keys with no text inside images, so that each language needs only a dictionary.
58. As a screen-reader user, I want each control row and the test strip announced with action and binding, so that I can use the tab without seeing it.

## Implementation Decisions

### Runtime input pipeline (order of one poll)

One poll runs these steps in this order. The keyboard reaches NoHitch's own keys (steps 4 and 5) in every Input Mode, so the player can never be locked out of NoHitch's menus.

1. **Read per slot.** Each of the four host pad slots is read with its family: the pad source returns `(PadFamily, PadState)` per slot, not a joined pad. The keyboard's keys are read as today.
2. **Last-input tracker.** Gets the per-slot `(PadFamily, PadState)` list (before any gate or merge), the keyboard's keys, and the mouse activity counters published by native mouse look, menu mouse and the stick-emulated mouse (motion counts, clicks, wheel). It returns the active family. A family switches only after input above a dead-zone held for a short time, so stick drift and one stray mouse nudge never flip it. With two pads, the slot whose input crossed the threshold last wins, so a DualSense plus an Xbox pad follow whichever was pressed last. Pure, clock injected, no Windows calls.
3. **Pad gate.** In Keyboard & Mouse Only every pad slot is zeroed here, before the merge, so a drifting pad moves neither the title nor the F10 menu. Then the slots are merged as today.
4. **NoHitch hotkeys.** F7/F8 (diagnostics), F9 and the new F1 are read and taken out of the keys, as F9 is today; the title never gets them. Alt+Enter stays where it is handled today (the window path), outside the gate.
5. **F10 menu.** Reads its keys (F10, arrows, Enter, Escape, Tab, Page Up, Page Down) and the merged pad, as today. In Keyboard & Mouse Only it is driven by the keyboard; in Controller Only it still reads its keys. While F10 is open it swallows all input, as today.
6. **Keyboard & mouse gate.** In Controller Only: the title's keyboard readings are emptied, the bindings-based mouse & keyboard pad (`mnk`) is skipped, the fixed fallback key table is skipped, native mouse look stops capturing the cursor and drops its deltas, and menu mouse stops moving the hover cursor, clicking and scrolling (the mouse paths read the same mode atomic).
7. **Deliver.** The merged pad, with the mouse & keyboard pad on top when allowed, goes to the title. In Auto nothing is gated, as today.

The current mode is one atomic read on the hot path; changing it never takes a lock the poll waits on.

### Modules

- **Pad type (Runtime, `gameinput` SDL module).** Bind `SDL_GetRealGamepadType` as an optional export, separate from the required export list, so an older `SDL3.dll` still loads pads. Map SDL types to three families: PS4, PS5 (and PS3) to PlayStation; everything else, including `UNKNOWN`, `STEAM`, `STANDARD` and the Nintendo types, to Xbox. One pure function `family_of(sdl_type) -> PadFamily`. The pad source trait's per-slot read returns the family beside the state.
- **Last-input tracker and Input Mode gate (Runtime, `gameinput`).** As in the pipeline above: two pure functions with injected clock and inputs.
- **Keymap store (Runtime, `mnk`).** Today's read-once layout becomes a swappable snapshot (an atomically swapped `Arc` read without blocking the poll). The parser stays, with one change: an output with an empty value (`Jump =`) parses as unbound instead of failing the file. A watcher on the Keymap's folder re-reads on change and swaps in the new layout only when the whole file parses, else keeps the last good layout and logs the line number. A read that fails with a sharing violation or another transient I/O error is retried a few times over a short window and never turns keyboard & mouse off. A file that is missing or parses badly at boot leaves keyboard & mouse off, as today, and the watcher turns it on as soon as a good file appears.
- **Keymap path in the Runtime.** `LARP_MNK_BINDINGS` wins, as today. When it is unset (a Runtime started without the Deck), the Runtime uses `bindings.ini` in its per-user state folder if one is there, else runs with no Keymap as today.
- **Live aim settings (Runtime, `mouselook`, menu mouse, `mnk`).** Each Keymap swap publishes `AimSensitivity`, `InvertY` and `MenuMouse` to atomics that native mouse look and menu mouse read every time, instead of values fixed at install.
  - The look hook and the menu-mouse hooks are installed whenever the supported title build runs, not only when the layout read at boot; `NativeAim = 0` at boot is the only switch that skips them (a change to `NativeAim` needs a restart and the Deck says so beside it).
  - Capture and deltas are gated live on "mouse & keyboard enabled (a layout is loaded) and the Input Mode allows mouse"; menu mouse is gated on that and on `MenuMouse`.
  - `InvertY` also applies to the stick-emulated mouse look in `mnk`, so it means the same thing on every build.
- **Sensitivity mapping (honest labels).** The two real engine parameters each get one slider, and nothing else is added:
  - **Mouse Look Sensitivity** writes `AimSensitivity`: the native 1:1 camera look (radians per mouse count). Shown as a friendly scale with the raw value in a tooltip.
  - **Wheel / Stick Mouse Sensitivity** writes `Sensitivity`: the mouse driving the right stick (the weapon wheel, and builds without native mouse look).
  - There is no separate aim-down-sights scale; the title applies its own.
- **Sprint Mode mapping.** Labels map to the four values `mnk` already accepts: Click to sprint (`click`, the default), Hold to sprint (`hold`), Tap to sprint (`tap`), Hold A to sprint (`holda`). No other value is written.
- **Runtime overlay places (`larp_gpu::overlay`).** A fourth place, `Place::Notice`, drawn at the bottom-right corner, with its own slot and two `pub` functions to show and hide it, matching the `pub` middle-place pair (the existing corner and top pairs stay `pub(crate)`). The Prompt Profile notice lives only there, so F9's 250 ms refreshes of the top-left corner never overwrite it and hiding F9 never blanks it. The notice's 2-second timer is owned by `gameinput`; the hide only clears the notice it showed (a newer notice restarts the timer).
- **Quick Controls Overlay (Runtime, `overlay` + `gameinput`).** A card drawn by the existing overlay text path in the middle place, from the same action table as the Deck, for the active family. It uses the overlay's printable-ASCII bitmap font: PlayStation buttons are spelled `Cross`, `Circle`, `Square`, `Triangle`, `L1`, `R2` and so on, and all in-game text is English ASCII. The card is a peek: it does not set the menu-open state, swallows no input, and does not release the cursor.
- **F1 and F10 precedence.**
  - F1 with F10 closed: toggles the card.
  - Opening F10 while the card shows: hides the card first, then F10 takes the middle place. Closing F10 does not bring the card back.
  - F1 while F10 is open: switches F10 to its Controls page; F1 again on that page returns to the page F10 was on. The card itself is never drawn while F10 is open, so the two never fight over the middle place.
- **F10 menu (Runtime, `settings`).** A Controls page: the card's content plus Mouse Look Sensitivity, Wheel / Stick Mouse Sensitivity, Invert Y and Input Mode, with the `SDL3.dll` notice when pad types are missing. Its writes go through the shared Keymap writer below. F10 writes only when the loaded Keymap is `bindings.ini` in the Runtime's per-user state folder. Any other path (a player-set one) and the no-Keymap case show the values read-only with one line: where to edit the file, or "open the Control Deck to create your Keymap".
- **Input telemetry bridge (Runtime, `larp-hle` to `larp-gpu`).** `larp-gpu` does not depend on `larp-hle`, so `larp-gpu`'s live telemetry module gains a small `pub` input-state cell (active family, mode, profile, pad list, SDL types status) that `gameinput` writes on change. The reporter reads it each period. The report is written on every period while the Runtime runs, including before the first frame and while no frame came in that period, so the Deck's badge updates during loading screens and pauses. The report types (`nohitch.telemetry.v1`) live in `larp-core` beside today's fields.
- **Device probe (Control Deck backend, Rust).** Lists HID devices through Raw Input (vendor, product, usage page, usage) without opening them, and XInput slots for Xbox pads. Classifies to the same three families. Behind a trait so tests inject fake devices. Never locks a device.
- **Live test strip (Control Deck backend, Rust).** Resolves how the Deck reads live presses:
  - **When it may open pads:** only while the Runtime is not running, the Deck is visible, and the Controls tab's test strip is on screen.
  - **"Runtime is running"** does not depend on telemetry. It is true while the Deck's own launched Runtime process is alive (the launcher already tracks it), or while a process snapshot finds a Runtime executable started some other way. The Deck checks it before opening SDL and every second while pads are open, and closes them at once when it turns true.
  - **SDL3 path:** the Deck loads the `SDL3.dll` shipped beside the Runtime on first use and keeps it loaded (no repeated load and unload). Before init it sets `SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS=0`; it never writes rumble, LED, lightbar or haptics. It opens gamepads, reads button and stick events and real pad types, and emits them to the strip.
  - **Closing:** on leaving the tab, hiding or minimising the Deck, and always before spawning the Runtime, it closes every SDL gamepad and quits the gamepad subsystem, and waits for that to finish before the Runtime starts.
  - **Without `SDL3.dll`:** falls back to the Raw Input probe for device identity and XInput for live Xbox buttons; PlayStation pads show as detected without live presses, with the matching hint line.
  - **While the Runtime runs:** the Deck opens no SDL or HID pad handles at all (no Bluetooth DualSense contention, no input to an unfocused game). The strip is paused with a plain notice, and the tab and badge show the active device from Runtime telemetry.
  - **Telemetry off (`NOHITCH_TELEMETRY=0`):** while the Runtime runs, the badge falls back to the Deck's own non-locking Raw Input + XInput probe (identity only, no SDL handles).
- **Action table (shared contract).** One list of actions with group (Movement, Camera/Aim, Actions, Menus/Map), the Keymap output name, the Xbox prompt, the PlayStation prompt (ASCII name for the overlay, shape id for the Deck), an i18n label key, a `linked` mark for shipped pairs that share a key by design, and an `optional` mark. `LookUp`, `LookDown`, `LookLeft` and `LookRight` sit in Camera/Aim as optional rows: empty slots by default, shown under an "Optional keyboard look" toggle, writable like any other row. The Deck's TypeScript and the Runtime's Rust each hold a copy checked equal by a test.
- **Key-token table (shared contract).** One canonical list of key tokens used by the Deck's capture, display and writer and by `mnk`'s key reader:
  - Named tokens: the ones `mnk` reads today (`Mouse1`-`Mouse5`, `WheelUp`, `WheelDown`, `Backspace`, `Tab`, `Enter`, `Shift`, `Ctrl`, `Alt`, `Esc`, `Space`, arrows, letters and digits) plus new ones `mnk` learns: `F2`-`F6`, `F11`, `F12`, `CapsLock`, `Delete`, `Insert`, `Home`, `End`, `PageUp`, `PageDown`, `Numpad0`-`Numpad9`.
  - Any other key (punctuation, numpad operators, OEM keys) is written as `0xNN` (its virtual-key code) and decoded to a readable name for display in the Deck.
  - The Deck always writes a named token when one exists. The wheel's internal codes (`0x0E`, `0x0F`) are never written as `0xNN`, and reserved keys are never written.
  - Because one unknown token fails the whole file in `mnk`, a contract test proves every token the Deck can emit parses in `mnk` to the same code, and every shipped token decodes in the Deck.
- **Keymap editor logic (Control Deck, TypeScript).** Pure functions over a parsed Keymap: `bind(slot, key) -> {patches, swapped?, refused?}`, `clear(slot)`, `reset()`. They return line patches (`output = tokens`), never a whole file; the backend writer applies them.

### Keymap location, seeding and the writer

- **Files.** The shipped `bindings.ini` beside the Runtime stays read-only and is the Reset to Defaults source. The player's Keymap is `bindings.ini` in NoHitch's per-user state folder (`%LOCALAPPDATA%\NoHitch\bindings.ini`, through the Deck's existing state-folder resolver and its override).
- **Seeding before launch.** Before spawning the Runtime, when the player has not set their own `LARP_MNK_BINDINGS` and the per-user Keymap does not exist, the Deck copies the shipped layout there (under the lock below). The Deck then always passes the per-user Keymap as `LARP_MNK_BINDINGS` (the launcher's layout lookup changes from "the file beside the Runtime" to this), so the Deck and the Runtime share one writable path from the first launch, and F10 never writes to the read-only shipped file. The Controls tab seeds the same way on its first write. `LAUNCHER_EXTRAS` and the launch preview text change to name the per-user Keymap.
- **New outputs after an update.** At the same moment (before launch and when the Controls tab opens), outputs the shipped layout has and the Keymap has no line for at all are appended from the shipped layout, under the lock. An output the player cleared keeps its empty line, so it is never re-added.
- **Player-set path.** When the player set `LARP_MNK_BINDINGS` themselves, that path wins as today. The Deck shows it read-only with one line saying where to edit it, and the F10 Controls page shows its values read-only with the same line. Neither writes to it. The Runtime still watches and reloads it.
- **No layout at all** (no player-set path, shipped file deleted, and seeding impossible): the Runtime's bindings-based mouse & keyboard is off and, as today, the fixed fallback key table drives the pad until a host pad has pressed something; native mouse look does not capture. Controller Only turns that fallback off too. The Deck says no layout was found and offers Reset to Defaults to create the Keymap.
- **One writer, shared.** A small Rust crate in the workspace's `crates/` folder, with no dependency on other NoHitch crates (only the standard library and the Windows bindings the workspace already uses), holds the key-token table, the `bindings.ini` line-preserving writer and the lock-and-replace routine. `larp-hle` takes it as a workspace crate. The Control Deck backend, which sits outside the workspace, takes it by relative path; its own lock file gains the entry and its CI and release builds are checked to still pass. It does not reuse the settings file's `[section]` writer: `bindings.ini` has no sections, `#` starts a comment anywhere on a line, and output names are case-insensitive. The writer follows how `mnk` reads the file:
  - **single-value settings** (`Sensitivity`, `AimSensitivity`, `InputMode` and the rest), where the parser keeps the last line: the writer patches that last occurrence and leaves earlier duplicates as they are;
  - **key outputs**, where the parser joins tokens across every line: an action's Primary and Secondary slots are its first two tokens in file order across all its lines, and the writer edits those tokens in place on whichever line holds them; tokens past the second slot are kept;
  - a patched line keeps its name's spelling, its position and any trailing comment; only the value changes;
  - clearing an output's last token leaves `Output =` (empty, unbound) so the player's choice survives updates;
  - outputs not in the file are appended;
  - every other line stays byte for byte, along with the file's line endings and any byte-order mark.
- **Cross-process write contract.** Every write from the Deck or F10 runs:
  1. take an exclusive `LockFileEx` lock on a sibling `bindings.ini.lock` in the same folder (waiting with a short timeout);
  2. read the current file from disk;
  3. apply the patches with the line-preserving writer;
  4. write a unique temp file beside it (`bindings.ini.tmp.<pid>.<seq>`) and `sync_all()`;
  5. replace the Keymap with `MoveFileExW` (replace existing, write through), retrying briefly on a sharing violation;
  6. release the lock. A failed write deletes its temp file and reports the error; the old Keymap stays whole.
  Two writers changing different lines both keep their change; for the same line the later write wins. The Runtime's watcher never reads a temp file.
- **Conflict rule for auto-swap.** A clash is the same key in two gameplay actions of the same context. Menu mouse clicks (`MenuMouse`) are a separate context and never clash with world bindings. Shipped pairs that share a key by design (`Sprint` and `LS` on Shift) are `linked` in the action table and never trigger a swap.
- **Reserved keys.** F1, F9, F10 always, and the Alt+Enter chord (Alt and Enter alone stay bindable; Enter is a shipped default); F7, F8 in diagnostics builds; while F10 is open the menu keys (arrows, Enter, Escape, Tab, Page Up, Page Down) go to the menu first.

### Settings and contracts

- **One owner.** The player's Keymap holds Input Mode, Prompt Profile and the notice switch as lines, beside the key slots and aim settings. There is no separate launch variable and no Deck-only copy: the Deck's `input-mode` row reads and writes the Keymap line, so a change made in F10 is never overwritten at the next launch.
- **`input-mode` migration.** Options become Auto, Controller Only, Keyboard & Mouse Only. A stored legacy value in `nohitch.deck-choices.v1` (`'Auto (KBM + Gamepad)'`, `'Controller Priority'`, `'Raw Mouse Priority'`) is migrated once into the Keymap as Auto, then dropped from Deck storage. `input-mode` joins `RUNTIME_WIRED_CATALOG_IDS` so it no longer shows Not wired yet.
- **New Keymap lines.** `InputMode` (`auto`, `controller`, `kbm`), `PromptProfile` (`auto`, `playstation`, `xbox`, `pc`), `ProfileIndicator` (`on`, `off`). Existing lines (`Sensitivity`, `AimSensitivity`, `NativeAim`, `InvertY`, `SprintMode`, `MenuMouse`) keep their names and values. Files without the new lines get defaults (Auto, Auto, on).
- **Telemetry.** `nohitch.telemetry.v1` gains optional, additive fields: `input.active_family` (`playstation`, `xbox`, `pc`), `input.mode`, `input.prompt_profile`, `input.pads` (list of `{family, name}` only, never serial numbers or device paths), and `input.sdl_types` (`ok`, `missing`, `old`). The TypeScript mirror and the Deck's runtime-feed adapter mark them optional and map them for the badge and the Controls tab; older readers keep parsing (tested below).
- **Control Deck backend commands.** `list_input_devices`, `read_keymap`, `write_keymap_lines`, `reset_keymap`, `start_input_test` / `stop_input_test`. The test emits a Tauri event stream `input-test://press` with `{family, input}` only under the lifecycle above.
- **Deck UI.** The read-only Controls list on the main page is replaced by the compact live device badge, which links to the Controls tab. `controls.*` i18n keys cover every label, prompt name and notice; `quickGuide.controls.*` the Quick Guide card. In the Deck, PlayStation prompts are drawn as vector shapes (cross, circle, square, triangle), never text inside images, and mirror correctly right to left. Localisation and right-to-left layout apply to the Deck only; the in-game overlay stays English ASCII.

### ADR 0003 rules

- The device badge and the test strip poll only while the Deck is visible; they stop at 0 Hz when it is hidden or the title is in front.
- No Deck toast or modal ever fires on a device change; the in-game notice is the Runtime's bottom-right notice.

## Testing Decisions

A good test here checks what a player would see or what the title would receive, through the highest seam that exists, never internal state.

- **Runtime unit tests (`gameinput`):**
  - `family_of` for every SDL type.
  - The last-input tracker switches on real pad input, on mouse motion, clicks and wheel from each of the three mouse paths, and on keys; ignores drift and a single nudge (fake clock); with two pads of different families it follows the one pressed last.
  - The Input Mode gate: Controller Only gives the title no keys, no `mnk` pad, no fallback-table pad, no look deltas, no menu-mouse hover, click or scroll; Keyboard & Mouse Only zeroes pads before the merge and still lets the keyboard drive F10; in both modes F1, F9, F10, the F10 menu keys (and F7, F8 in diagnostics) still act.
  - A missing `SDL_GetRealGamepadType` export still loads pads and reports Xbox.
- **Runtime unit tests (`mnk` and live aim):** the shipped layout still parses; a changed file swaps the layout; a broken file keeps the last good one and names the line; a read hitting a sharing violation is retried and keyboard & mouse stays on; a missing or broken file at boot leaves it off and a good file written later turns it on; an empty value parses as unbound; new lines parse and old files get defaults; the four Sprint Mode values parse; with the variable unset the per-user Keymap is used; a swap updates look sensitivity, Invert Y and Menu Mouse without a restart; Invert Y flips the stick-emulated look; the look hooks install with no layout at boot and stay idle until one loads.
- **Shared writer crate tests:** patches keep comments (whole-line and trailing), unknown lines, case, line endings and byte-order mark; a single-value setting with duplicate lines is patched on the last one and the parser reads the new value; slots spread across two lines are edited in place; tokens past the second slot are kept; a cleared last token leaves an empty line that parses as unbound; missing outputs are appended; the update merge adds only outputs with no line. Two processes writing different lines at once both keep their change (lock); a writer killed before the replace leaves the old file whole and a temp name the watcher ignores; temp names are unique per process and write.
- **Key-token contract test:** every token the Deck can emit parses in `mnk` to the same code; `0x0E`, `0x0F` and the reserved keys are never emitted; every token in the shipped layout decodes for display.
- **Runtime tests (`overlay`, `settings`):** the notice place shows for 2 seconds, not when off, and survives F9 toggling on, refreshing and off; F1 toggles the card and gameplay input still reaches the title while it shows; F1/F10 precedence as specified; the F10 Controls page writes the right Keymap lines and keeps comments; with a player-set path or no Keymap F10 writes nothing and shows the read-only line.
- **Runtime telemetry tests:** the new optional fields appear in the written report, including a report written with zero frame samples; an old-reader fixture still parses it.
- **Control Deck Rust unit tests:** the device probe classifies fake Raw Input and XInput devices (Sony gamepad, Xbox pad, generic pad, keyboard, mouse, nothing visible); the test-strip lifecycle (with a fake SDL) opens pads only when the Runtime is not running and the strip is visible, closes them and quits the subsystem on tab leave, hide and before spawn, loads the library once, falls back to Raw Input + XInput when it is missing, and opens no pad handle while the Runtime runs (its own child or one found by the process snapshot), with telemetry on or off; seeding copies the shipped layout once, never overwrites an existing Keymap, and is skipped for a player-set path; the launch plan passes the per-user Keymap and keeps a player-set path winning.
- **Vitest + React Testing Library (behaviour):** Controls tab groups and Xbox reference column; optional keyboard-look rows; rebind, auto-swap notice, reserved-key refusal, Escape cancel, clear, Reset to Defaults; test strip lights the row for a fed press event and shows the paused notice while the Runtime runs; Prompt Profile switches on fed device events and respects a lock; the two sensitivity labels and four Sprint Mode labels write the right values; badge text from fed telemetry and from the local probe; Quick Guide controls card; right-to-left layout; `nohitch.deck-choices.v1` legacy `input-mode` migration; the old Controls list is gone and the badge links to the tab; every string comes from an i18n key.
- **Contract test:** the TypeScript and Rust action tables are equal.
- **Built-app proof:** the built Control Deck, driven as a player would (open Controls, rebind, reset, test strip with a fed event), recorded as proof and judged by an independent reviewer. Real pads in a real game are a separate hardware run; until it happens they are listed as not checked.
- Gate before merge: `node tools/verify-all.mjs`, `cargo test --workspace --all-features`, `node tools/privacy-check.mjs`.

## Out of Scope

- Patching, replacing or recolouring a title's HUD glyphs, textures or other files.
- Replacing Steam Input, DS4Windows or any other translation layer.
- DualSense adaptive triggers, lightbar, touchpad and gyro remapping.
- Per-title Keymaps or binding profiles.
- Pad button remapping (only keyboard & mouse are rebound).
- A separate aim-down-sights sensitivity.
- A pad button or chord that opens F10.
- PlayStation glyph shapes or non-English text in the in-game overlay.
- More than one local player.

## Further Notes

- Branch: `feat/input-modes-and-controls` off `dev/fps`. It must merge cleanly with `dev/quick-guide` (which owns the Quick Guide card structure the new Controls card joins) and `feat/multi-language` (which owns the i18n dictionaries the new `controls.*` keys join). Whichever lands second rebases and adds its keys or card to the other's structure.
- ADR numbering: 0004 and 0005 sit on `feat/pipeline-compile-10x`; 0006 was not found on any branch checked. This ADR keeps the number 0007 it was assigned.
- Hard-coded product-ID tables are not used: the Runtime asks SDL3 for the real pad type, and the Deck uses the Sony vendor ID with the HID gamepad usage, or SDL3 when it may open pads.
