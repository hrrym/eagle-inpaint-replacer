# Contributing

Use English for commit messages, code comments, test descriptions, and the master locale. Keep changes focused and include the checks you ran in the pull request.

## Add a translation

1. Copy [frontend/locales/en.json](frontend/locales/en.json) to `frontend/locales/<language-tag>.json`. Use a BCP 47 tag such as `pt-BR`.
2. Translate the values. Keep every key and named placeholder such as `{cost}` and `{count}`. Placeholders can appear in a different order. Include punctuation and line breaks that read naturally in the target language.
3. Add one entry with the matching `id` and the language's own display `name` to [frontend/locales/index.json](frontend/locales/index.json). Follow the surrounding JSON comma convention.
4. Run `node --test tests/test_i18n.js` from the repository root. Open Settings and check the new language, including dialog text, tooltips, and accessible labels.

A new locale needs one translation file and one entry in the index. Update each existing locale when you add or change an English key.

## Check code changes

Use Windows with MSVC, Rust, WebView2, and Node.js. From the repository root:

```powershell
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
node --test tests/test_inpaint_ui.js
node --test tests/test_i18n.js
Set-Location src-tauri
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets --features tauri/test -- -D warnings
```

Development tests use temporary data and local mocks. Keep real tokens, library contents, and local paths out of patches and issue reports.
