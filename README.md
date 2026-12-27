# shinki-emu-flyingshine-dsf

ShinkiEMU ABI v4 core for the FlyingShine DSF engine (`PackOnly` / `PackPlus`
`.pd` containers with textual `.dsf` scripts). The implementation is driven by
game data instead of a title allowlist: archives, scripts, flags, layouts,
CG/voice/BGM indices and menu state are read from the release files.

## Engine capabilities

- **Containers**: `PackOnly` and `PackPlus` archives (`script.pd`, `cg.pd`,
  `cgx.pd`, `bgm.pd`, `se.pd`, `voice.pd`). Index entries use the signed
  8-bit offset/size mask; `PackPlus` payloads are XORed with `0x0a`. `cg.pd`
  and `script.pd` are required; `cgx.pd`, `bgm.pd`, `se.pd` and `voice.pd` are
  optional, and archive/file lookup is case-insensitive.
- **Scripts**: textual `.dsf` VM with `IF`/`JMP`/`CALL`/`RET`/`JF`, variable
  assignments, labels, `CSQ` choice menus, `GL`/`GS`/`GI`/`GO`/`GP` layers,
  `AL` recorded flash frames, `SEF` screen effects, `BC` backdrop,
  `TS`/`TWS`/`TL`/`TP`/`TH`/`TC` text paging, `WVP`/`WVS`/`SEF`
  voice/BGM/SE channels, `WT` waits, `MVP`/`MVS` MPEG program-stream movies,
  `WOPEN`/`WCLOSE` window modes and `GP`/`GI` layer transitions.
- **Text**: GBK (Chinese patches) and Shift-JIS (original releases) are
  auto-detected; `text_encoding` forces either. Text is shaped and rasterized
  through CoreKit's `roukaku-text` with the bundled Noto Sans SC font. `TWS`
  selects the original window styles: `0` is the bottom `x0120` window,
  `1` is full-screen text over the `xalpha00` dim overlay, and `2` is
  full-screen text without an overlay; missing assets fall back to drawn
  panels. Line height and text offsets follow the engine's 800x600 layout.
- **Presentation**: Native builds can submit ordered GPU scenes to Manager.
  The stage retains 800×600 logical coordinates and a 4:3 content viewport.
  Requested raster sizes range from 320×240 to 4096×4096. Immutable sprites
  can use Manager's optional asset upscaler. Glyphs are rasterized at the
  viewport density; movie frames and flash snapshots bypass asset upscaling.
  The original software canvas remains available without GPU services and on
  the Web. See [presentation coverage](docs/coverage/presentation.md).
- **Audio**: Ogg Vorbis decoded with CoreKit's `decode_audio`, mixed as 48 kHz
  stereo f32 on the core's single audio thread and written through the host
  `shinki.emu.audio_output` service. DSF archives mask the first Ogg page's
  segment-count byte while leaving the CRC and Vorbis identification packet
  intact; the core repairs that byte before decoding. Headless runs use the
  requested clocked `nullaudiodevice`; no physical device is opened.
- **Video**: script-selected `.avi` MPEG-PS movies are decoded through CoreKit's
  `VideoDecoderWorker` (pure Rust plmpeg path) and presented on the 800x600
  canvas; a click skips playback and playback runs once.
- **Menus**: title, scenario selection, load/save (10 pages x 10 slots plus
  quick slot), configuration, extras (CG gallery, scene replay, BGM player),
  in-game menu, and ending credits. Menu structure is data-driven: routes come
  from `scr.dsf` `$B` dispatch, gallery entries and scene unlocks from `.def`
  files and the `zkaisou.dsf` scene table, BGM entries from script `WVP`
  references, and UI sprites are used when the release archive provides them
  with generic text fallbacks otherwise. All script variables assigned through
  the VM persist in `profile.json` under `<game>/.shinki/flyingshine/`;
  configuration values persist there as well, with RESET and CANCEL behavior.
  In-game SAVE, LOAD and CONFIG keep the active text page and return to it.
- **Saves**: JSON slots under `<game>/.shinki/flyingshine/saveNNN.json`
  store VM position, call stack, variables, layers, backdrop, text,
  text-window style, wait kind and BGM. Slots 1–100 are mirrored to original
  `player001.dat`–`player100.dat`, the quick slot is `player101.dat`, and the
  original auto-save `player000.dat` is eligible for quick/latest load.
  Native saves are imported when newer than
  the JSON mirror, recovering variables, call stack/PC, route branch from the
  script stack, layer names/positions, window style and the current text page.
  `global.dat` and `omake.dat` flags are imported at startup and written back
  alongside `profile.json`, preserving unrelated existing records.

## Build and release

```sh
cargo build --release
```

The artifact is `target/release/shinki_emu_flyingshine.dll` on Windows.
It targets ShinkiEMU ABI v4 (`shinki.emu.native.c.v4`, CoreKit
`91fd68a72d7d2c2f30826a986572f6d21a23a401`).

Run the producer with the target toolchain prepared by CoreKit. For example:

```sh
python .shinki/core-ci.py --target x86_64-pc-windows-msvc --mode standalone --out target/core-build-input
```

The producer runs native tests when the host matches the target and writes the
locked Cargo build log. CoreKit resolves the dependency and license closure,
stages and verifies the packages, then publishes reviewed release tags.

Standalone targets are Windows and Linux x64, macOS x64 and ARM64, and Android
x64 and ARM64. iOS and OpenHarmony ARM64 use signed-host composition inputs
and require separate assembly. These build targets do not establish device
compatibility. Web needs a browser I/O and threading adapter.

Import the ZIP in Manager, or run it directly:

```sh
shinki-emu-headless run --core dist/*.zip --game-dir <game> \
  --audio-device nullaudiodevice --frames 180 --output artifacts/run
```

## Configuration

| Field | Values | Meaning |
| --- | --- | --- |
| `text_encoding` | `auto` (default), `gbk`, `sjis` | Script decoding. Auto picks the lower-mojibake decoding. |

## Controls

- Left click / Enter / Space: advance text, confirm, activate menu button.
- Right click / Escape: in-game menu (save, load, auto, config, title, return).
- F5: quick save; F9: quick load while waiting for text.
- Wheel up: advance text.
- 1/2/3: select choice option.

## Quality and acceptance notes

- `FLYINGSHINE_TRACE=1` appends VM/script trace lines and `IF` evaluations to
  `<game>/.shinki/flyingshine/trace.log` for diagnostics.
- `FLYINGSHINE_AUDIO_TRACE=1` prints CoreKit Ogg decode results and the first
  host sink write to stderr.
- `FLYINGSHINE_AUTO_TEXT=1` and `FLYINGSHINE_AUTO_CHOICES=1,2,...` are
  isolated QA hooks used to replay whole routes through Manager/headless without
  long real-time waits. They do not alter normal play or choices.
- CARNIVAL sample validation (Chinese GBK patch, 800x600 assets) executed every
  script route and branch scene through the headless core: A/B/C true routes,
  A/B bad endings, final ending A (`ed03`), `cva101` both choices, and the
  `cva201`, `cva301`, `cva401`, `cva501`, `cva601`, `cvb701` branch scenes.
  The merged final profile reaches 17/17 scene flags and 124/124 CG flags with
  `$END=1`, `$N_SINARIO=3` and `$S_END01..03=1`; every run returned to
  `WOPEN 0 TITLE`.
- UI and media checks covered boot logo/movie skip, title and scenario menus,
  TWS 0 bottom-window and TWS 1 full-screen dim narration frames, quick
  save/load and load-screen slot resume, scene replay launch with the optional
  audio archives absent, in-game SAVE background and slot restore,
  in-game CONFIG persistence and return to the active page, extras/config/BGM
  screens, Ogg decode/mixing on the clocked null device, and Manager v2
  package loading through `shinki-emu-manager headless`.
- Headless save/load evidence: `tests/headless/load-and-advance.json` (recorded
  checkpoints in `tests/headless/load-and-advance.md`) advances CARNIVAL text,
  saves slot 01, returns, loads slot 01 and confirms the restored page hash
  matches the pre-save page before advancing to the next page.
- Not validated: audible output on a physical device, Japanese original
  release data (only the GBK CARNIVAL sample is available locally), and manual
  round-trip save exchange with the original executable.
- Manager integration requires the host engine-family entry
  `flyingshine-dsf` and the `script.pd` PackOnly/PackPlus recognition rule;
  both are generic and do not name this core. The v2 ZIP was verified through
  `shinki-emu-manager headless` with game recognition, package validation and
  clocked `nullaudiodevice`.

