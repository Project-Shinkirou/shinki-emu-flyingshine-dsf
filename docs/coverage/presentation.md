# DSF presentation coverage

Adapter baseline 32acb3d. The 800 × 600 VM originally flattened all layers in
Canvas before publishing a CPU lease. The optional path uses CoreKit e1de471
and RoukakuEngine 4dcf89a. No command dispatch, script loading, audio clock,
input coordinates, profile or save layout changes are required.

| ID | Drawing operation | Original branch | Target |
| --- | --- | --- | --- |
| V1 | GL/GS/GI/GO/GP, CG, screens and window plates | PNG source and opacity, native or fitted | Preserve owner, destination, order and alpha. Register only independent static uploads. |
| V2 | TWS, TP/TH, choices and menus | Packaged glyphs and shadow, logical layout | Rerasterize coverage with TextScene at viewport density without changing hit boxes. |
| V3 | AL and MPEG | Recorded composite or decoded frame | Transient, no filtered registration. |
| V4 | BC and SEF | Fill, darken, impact or flash | Ordered clear, rectangles or transient blend. |
| V5 | Open, publish and close | CPU-only, rejects render extents | Optional GPU target and original CPU fallback; leave CPU output pending during hosted submission. |

## Local evidence

| Scope | Check | Result |
| --- | --- | --- |
| Windows x86_64 | Locked library build and unit tests | Six passed, including first/reused/released textures, declined registrations, alpha, transient exclusions, 4K glyph coverage and draw order, and letterbox input. |
| CARNIVAL, GBK, isolated assets | Manager paired GPU capture, Vulkan, 3840 × 2160 | The title binds seven independent assets. Two synchronized frame pairs differ between Lanczos3 and Anime4K CNN Upscale M plus Lanczos3. Content occupies x=[480,3360), y=[0,2160). No final-frame filter. |
| CARNIVAL | Manager Headless with a clocked null sink | 180 samples, seven CPU frames at 800 × 600. |
| CARNIVAL | Existing save/load replay on a development build | The stock 650-tick timeline ran ahead of the VM. With waits extended to 2100 ticks and the same input order, the pre-save, post-save and restored pages matched the recorded page hash. The following page differed. Other timed captures are not asserted identical. |

The default branch workflow declares six native packages, two signed assembly
inputs and a browser build. This is local development evidence only. No package,
distribution entry, device audio or mobile device was tested.

The wasm32-unknown-emscripten library passed locked cargo check with Emscripten 6.0.6. Browser execution and cross-target assembly remain unverified.
