# Eagle Inpaint Replacer

[English](README.md) | [日本語](README.ja.md) | [简体中文](README.zh-CN.md) | [한국어](README.ko.md)

![Eagle Inpaint Replacer](assets/banner.jpg)

Eagle Inpaint Replacer is a Windows desktop app for editing images in an Eagle library with NovelAI V5 inpainting. Paint a mask and optional underpaint on separate layers, generate one to four candidates, compare the masked area before and after, and use a candidate as a temporary base for further editing.

This is an unofficial project independent of NovelAI (Anlatan) and Eagle (OGDesign).

## Install and verify

Download `eagle-inpaint-replacer.exe` and `SHA256SUMS.txt` from [Releases](../../releases). The executable is unsigned, so Windows SmartScreen may display a warning. Compare the hash with the value in `SHA256SUMS.txt` before running it, or build the executable yourself from the matching release tag.

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath .\eagle-inpaint-replacer.exe
```

## Set up and edit

1. Start Eagle and open a library. The default API address is `http://localhost:41595`. Change it in **Settings** if needed, then restart this app.
2. In **Settings**, save a NovelAI API token beginning with `pst-` to Windows Credential Manager, then test the connection. The `NAI_API_TOKEN` environment variable takes precedence when set.
3. In **Settings**, browse to a folder outside your Eagle library and confirm it as your backup folder. This enables replacement and undo. Dry run starts enabled.
4. Browse or search Eagle folders and select an image. Paint the mask and optionally underpaint. Choose a model, guidance scale, and sampler. V5 Full supports 1–28 steps in this app. V5 Full Medium uses 14 steps and Euler Ancestral, with negative prompts disabled.
5. Review the Anlas estimate, generate candidates, and compare results. Each click of **Generate candidates** adds one run, with up to five waiting in order. **Cancel queued** removes waiting runs while the current run finishes.
6. The active image's candidate pool holds up to 24 results across runs. Remove individual candidates or select **Clear pool**. With dry run off, replace the Eagle image from any candidate or the promoted base. **Settings** controls whether a successful replacement clears the pool.

Replacing an image overwrites the original file inside the Eagle library. Keep an independent backup of your library. Before replacing an image the app saves the first original and retains up to five previous revisions. You can undo a replacement or restore the first original. JPEG images are recompressed on apply.

Anlas estimates are approximate. Review the estimate and your NovelAI balance and usage before approving a paid request. You are responsible for any charges. Paid generation starts disabled. The app checks your balance, the per-request and session limits, and the amount you approved. It locks generation when charges need review.

### Keyboard shortcuts

- `M` mask, `B` underpaint, `I` or Alt + click eyedropper, `E` eraser.
- `[` and `]` resize the brush. The ring shows the brush or eraser area. Scroll over the canvas to zoom around the cursor. Space + drag or middle-button drag pans. **Fit** resets the view. Ctrl + Z undoes a stroke on the active layer.
- In the editor, use Left / Right or `A` / `D` to move between images. In a candidate preview, use Left / Right to change candidates, Space to toggle before and after, and Esc to close.

## Build from source

Use Windows 10 or 11 with WebView2, a current stable Rust MSVC toolchain, and Visual Studio Build Tools with **Desktop development with C++**. Run the following from the repository root:

```powershell
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
Set-Location src-tauri
cargo build --release --locked --features tauri/custom-protocol
```

The executable is at `src-tauri/target/release/eagle-inpaint-replacer.exe`. See [Contributing](CONTRIBUTING.md) for code and translation checks. The project is distributed under the [MIT License](LICENSE).
