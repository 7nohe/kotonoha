# 開発者向けドキュメント

[English](./DEVELOPMENT.md) | [利用者向けドキュメント](../README.ja.md)

## スタック

- **アプリ**: Tauri 2 + React + TypeScript (Vite)
- **音声認識**: whisper.cpp ([whisper-rs](https://github.com/tazz4843/whisper-rs) 経由、Metal)、Silero VAD (whisper.cpp 内蔵)
- **翻訳・サマリ**: [Ollama](https://ollama.com) HTTP API (`localhost:11434`、NDJSON ストリーミング)
- **システム音声**: [cidre](https://github.com/yury/cidre) による Core Audio process taps (macOS 14.4+)、不可時は ScreenCaptureKit ([screencapturekit-rs](https://github.com/svtlabs/screencapturekit-rs)) に自動フォールバック
- **マイク**: cpal
- **オーバーレイ**: [tauri-nspanel](https://github.com/ahkohd/tauri-nspanel) の非アクティベート・フローティングパネル

## セットアップ

必要なもの: Node.js 22+ / Rust 1.77.2+ / CMake (`brew install cmake`) / Xcode Command Line Tools

```sh
npm install
npm run tauri dev      # 開発 (Rust + フロントを watch)
npm run tauri build    # リリース .app → src-tauri/target/release/bundle/macos/
cargo test --manifest-path src-tauri/Cargo.toml
```

## アーキテクチャ

```
mic (cpal) ──────────┐  RTコールバック: ロックフリーの rtrb リングバッファのみ
system (CATap/SCK) ──┤
                     ▼
        パイプライン worker スレッド (ソースごと)
        ダウンミックス → 16kHz リサンプル (rubato) → Silero VAD セグメンタ
        (発話中 1.5〜6s ごとに PARTIAL (推論が遅いほど間を空ける)、無音 600ms か 12s 上限で FINAL。
         上限のときは末尾 4s の最も静かな所で切り、残りは次の発話へ)
                     ▼
        whisper スレッド ×1 (Metal、推論を直列化、
        古い partial はまとめて破棄)
                     ▼ "transcript" イベント
        ┌────────────┴────────────┐
        ▼                         ▼
   オーバーレイ webview      翻訳キュー (tokio)
   (React で字幕描画)        → Ollama ストリーミング → "translation" イベント
                            → 履歴 (エクスポート / サマリ)
```

`src-tauri/src/` の主要モジュール:

| モジュール | 役割 |
|---|---|
| `pipeline.rs` | キャプチャバックエンドの結線、worker スレッド、partial/final ジョブ制御 |
| `audio/` | mic (cpal)、system (SCK)、system_catap (Core Audio taps)、リサンプラ |
| `stt/` | whisper エンジンスレッド、VAD セグメンタ、モデルカタログ & ダウンロード |
| `translate/` | Ollama クライアント (chat / ストリーミング / サマリ)、翻訳キュー |
| `overlay.rs` | NSPanel 変換、ウィンドウレベル・collection behavior、配置、コンテンツ追従リサイズ (ウィンドウが字幕バーに密着するため、バーの外のクリックは下のアプリに届く) |
| `history.rs` | セッション発話履歴の蓄積、JSONL への逐次永続化 (`app_data_dir/sessions/`)、保存済みセッションの一覧・書き出し、Markdown エクスポート |

## 開発時のコード署名

`tauri.conf.json` は `"signingIdentity": "-"`(ad-hoc)で、クローン直後からビルドできます。macOS のプライバシー権限 (TCC) はコード署名に紐づくため、ad-hoc のままだとリビルドのたびに権限が再要求されます。証明書がある場合:

```sh
export APPLE_SIGNING_IDENTITY="Apple Development: Your Name (TEAMID)"
```

これで権限の許可がリビルド後も保持されます。

## ハマりどころメモ(該当箇所を触る前に読むこと)

- **オーバーレイウィンドウ**: `tauri.conf.json` で `alwaysOnTop` / `visibleOnAllWorkspaces` を**設定しないこと** — Tauri が setup 後に collectionBehavior を上書きし、フルスクリーンアプリの上に表示するための `fullScreenAuxiliary` が消えます。パネル設定は `src-tauri/src/overlay.rs` に集約。ウィンドウ配置は必ず論理座標で行うこと(スケールの異なるマルチディスプレイで物理ピクセルを混ぜると画面外に飛びます)
- **字幕バーの大きさ**: バーは幅 680px・行数固定です。ウィンドウのリサイズは `set_size` と `set_position` の 2 段階なので、文字に合わせて伸び縮みさせると途中結果のたびに揺れます。CSS の `backdrop-filter` は背後のアプリに届かないため、読みやすさは背景の濃さだけで確保します (`src/windows/overlay/overlay.css`)
- **whisper.cpp の VAD**: `WhisperVadContext` は呼び出しごとに処理時間が線形に伸びるため、セグメンタ内で定期的に再生成しています (`stt/segmenter.rs`)
- **終了パス**: プロセス終了前に whisper スレッドを join すること — ggml の Metal コンテキストが生きたまま落とすと static デストラクタで abort します (`commands::shutdown`)
- **モデルの解放**: キャプチャを止めて 60 秒後に whisper のモデルを捨て、Ollama のモデルも降ろします (`commands::unload_later`)。開始・停止・解放は `AppState::capture_lock` で必ず 1 つずつ行うこと
- **Ollama の `num_ctx`**: 翻訳は先読みと本番で同じ値を渡すこと。違うと Ollama がモデルを読み直します。指定しないと、メモリの多い Mac では文脈の分だけで数 GB を確保することがあります (`translate/ollama.rs`)
- **設定ウィンドウ**: 開いている間だけ存在します (`"create": false`)。隠したまま残すと WebKit のプロセスが 1 つ常駐します (`commands::show_settings`)
- **Swift rpath**: screencapturekit crate は Swift ブリッジを含むため、バイナリに `/usr/lib/swift` への rpath が必要 (`build.rs`)
- **dev プロファイル**: whisper / DSP 系ネイティブクレートは dev でも `opt-level = 3` — デバッグ最適化ではリアルタイム音声処理に間に合いません (`Cargo.toml` の profile overrides)
- **CATap と SCK**: Core Audio tap バックエンドは画面収録権限(と macOS 15 の定期再確認)を完全に回避できますが、tap 作成に失敗すると ScreenCaptureKit に静かにフォールバックします。どちらが使われたかは `[audio] system backend: ...` ログで確認
- **CATap の集約デバイスにはサブデバイスが必要**: macOS 26 では、tap だけの集約デバイスに対する `AudioDeviceStart` が(システムオーディオ録音の許可済みでも)`'nope'` で拒否されます。Apple の AudioCap サンプルと同様に、出力デバイスを `kAudioAggregateDeviceSubDeviceListKey` に含める必要があります (`system_catap.rs`)

## リリース

`v*` タグを push すると[リリースワークフロー](../.github/workflows/release.yml)が起動し、Apple Silicon ランナーで `.dmg` をビルドして**ドラフト**の GitHub Release に添付します:

```sh
git tag v0.1.0
git push origin v0.1.0
```

公開はワークフローの完了後に行ってください。公証用の secrets を設定している場合、最後のステップで `.dmg` 自体も公証し、ドラフトの添付ファイルを差し替えます。完了後、Releases ページでドラフトを確認して公開してください。

secrets 未設定の場合は ad-hoc 署名になります。署名・公証済みビルドにする場合のリポジトリ secrets:

| Secret | 値 |
|---|---|
| `APPLE_CERTIFICATE` | "Developer ID Application" 証明書の `.p12` を base64 化したもの |
| `APPLE_CERTIFICATE_PASSWORD` | `.p12` のパスワード |
| `APPLE_SIGNING_IDENTITY` | 例: `Developer ID Application: Your Name (TEAMID)` |
| `APPLE_API_ISSUER` / `APPLE_API_KEY` / `APPLE_API_KEY_BASE64` | 公証 (推奨): App Store Connect API キーの Issuer ID・Key ID・`.p8` の base64 |
| `APPLE_ID` / `APPLE_PASSWORD` / `APPLE_TEAM_ID` | 公証 (代替): Apple ID・アプリ用パスワード・チーム ID |

## デザインアセット

`design/logo.svg`(アプリアイコンのソース)と `design/tray.svg`(メニューバー用テンプレートグリフ)。編集後:

```sh
# アプリアイコン: qlmanage でレンダリング (ImageMagick は SVG グラデーションを壊す) → squircle マスク
qlmanage -t -s 1024 -o /tmp design/logo.svg
magick -size 1024x1024 xc:none -fill white -draw "roundrectangle 0,0 1023,1023 230,230" PNG32:/tmp/mask.png
magick /tmp/logo.svg.png -background none -gravity center -extent 1024x1024 /tmp/mask.png -alpha off -compose CopyOpacity -composite PNG32:app-icon.png
npm run tauri icon app-icon.png   # src-tauri/icons/ を再生成 (tray.png は保持される)
```

メニューバーグリフ (`src-tauri/icons/tray.png`) は**黒+アルファのみ**であること(macOS のテンプレート画像)。SVG からではなく ImageMagick のネイティブ描画でレンダリングしてください。
