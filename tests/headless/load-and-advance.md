# Headless load and advance replay

Replay: `tests/headless/load-and-advance.json`

Command:

```sh
shinki-emu-headless run \
  --core dist/shinki-emu-core-shinki-emu-flyingshine-dsf-0.1.0-windows-x86_64.zip \
  --game-dir E:/Games/CARNIVAL \
  --audio-device nullaudiodevice \
  --frames 650 \
  --script tests/headless/load-and-advance.json \
  --output .work/carnival-load-advance
```

The replay covers boot-to-title input skip, START, scenario A, two text
advances, in-game SAVE to slot 01, return from the save screen, in-game LOAD of
slot 01, restored-page display, and one more advance.

Observed on 2026-12-24 with CARNIVAL (GBK sample, 800x600):

| Checkpoint | Meaning | Pixel hash |
| --- | --- | --- |
| `01-title` | Title menu | `sha256:501b8c4b8c9bda500656f62fc47c681b1147fe80d96f5f8661de715a8673d82b` |
| `02-page1` | First dialogue page | `sha256:344dcc98113878d078fedac32f21955c2ad4d91a2ba6ad24faf1523ee5fc1546` |
| `03-page3` | Page before saving | `sha256:c33f079e7d808fe25737242a7b3f0ad99c0927752647612e19cfe553f3e4e4b0` |
| `04-save-screen` | Empty SAVE screen | `sha256:e9efb0aacc7950783720b0195cd6e4a3bfd5e2a2f893791c7904e3e82fe86660` |
| `05-saved` | Slot 01 saved | `sha256:3e97a7ec4c4ede665c8f3f0b6a724646f53bc81c2c1dff1fc2277f0428fcf66a` |
| `06-after-save` | Returned to page | `sha256:c33f079e7d808fe25737242a7b3f0ad99c0927752647612e19cfe553f3e4e4b0` |
| `07-load-screen` | LOAD screen with slot 01 | `sha256:a66fbe9c9f23f2868c5c8218a99f67836afc3184be92f115e2b2f2016980caa7` |
| `08-loaded` | Restored page | `sha256:c33f079e7d808fe25737242a7b3f0ad99c0927752647612e19cfe553f3e4e4b0` |
| `09-advanced` | Next page after load | `sha256:b921702e953893893864a5a58c169cc382d26f7336898a220fc2cbb226661894` |
| `frame-000650` | Next page settled | `sha256:112a2abf21eaa9ae788aa7ba09a07d5f3ddba259ca8020728fae270033867208` |

`08-loaded` matches `03-page3`, confirming the save restored the same text
page; `09-advanced`/`frame-000650` differ and render the following page.
