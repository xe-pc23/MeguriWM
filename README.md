# MeguriWM

macOS（Apple Silicon）向けの Rust 製タイリングウィンドウマネージャ。

## 概要

- **パフォーマンス重視**: SkyLight などの macOS 非公開 API や Dock への注入を活用し、低遅延なウィンドウ操作・アニメーション・ボーダー描画・仮想ワークスペースなどを実現しています。
- **SIP 要件**: Dock ブリッジには、下記の SIP 3 項目の無効化が必要です。ファイルシステム保護など、ほかの項目は有効のまま使えます。
- **対応バージョン**: **macOS 26.2** で開発しています（macOS 27 でも動作報告あり）。非公開 API を多数利用しているため、他の macOS バージョンでは機能しない可能性があります。

## 前提条件

- Apple Silicon Mac / macOS 26.2 以降（27 でも動作報告あり）
- `csrutil status` で **Debugging Restrictions**、**NVRAM Protections**、**Boot-arg Restrictions** がすべて `disabled` であること。SIP が完全に無効な構成も利用できます。
- 稼働中のカーネルに `-arm64e_preview_abi` が設定されていること（設定後の再起動が必要）
- Rust（edition 2024 対応）と Xcode Command Line Tools
- yabai / skhd などの他のウィンドウマネージャが稼働していないこと

`meguriwm doctor` で前提条件を満たしているか確認できます。

## インストール

```sh
cargo install --path crates/meguriwm
meguriwm service install
meguriwm service start
```

- `meguriwm service install` は `~/Applications/MeguriWM.app` と launchd エージェント（`~/Library/LaunchAgents/com.heisannn.meguriwm.plist`）を作成します。
- `meguriwm service start` は Dock ブリッジの注入（`sudo` のパスワード入力が必要）とサービスの起動を行います。ログイン後や Dock の再起動後も、ブリッジを再注入するため `meguriwm service start` を実行してください。

## プライバシーとセキュリティの設定

インストール後、macOS の **システム設定 > プライバシーとセキュリティ** から `~/Applications/MeguriWM.app` に権限を付与してください。

- **アクセシビリティ（必須）**: **アクセシビリティ** の「+」から `~/Applications/MeguriWM.app` を追加して有効化します。
  - ローカルの自己署名証明書で署名されるため、通常は再ビルドしても許可が維持されます。
  - ターミナルから `meguriwm run` 等を直接実行する場合は、実行元のターミナルアプリにも許可が必要です。
- **画面収録（任意・推奨）**: **画面収録とシステムオーディオ録音** に `~/Applications/MeguriWM.app` を追加すると、ウィンドウタイトルの取得やマウスリサイズ時の描画補完が有効になります（未許可でも動作します）。

## 設定と運用

- **設定ファイル**: `~/.config/meguriwm/meguriwm.lua`（Hyprland 互換の Lua 設定）。未作成時は組み込み設定で動作します。見本は [default.lua](crates/meguriwm/src/config/default.lua) を参照してください。
- **サービス操作**: `meguriwm service status` / `stop` / `restart` / `uninstall` が利用できます。再ビルド後は `meguriwm service restart` で反映されます。
- **ログ**: `~/Library/Logs/meguriwm/meguriwm.log`

## Agent Skill (`skills/meguriwm`)

コーディングエージェント向けに、MeguriWM の Lua 設定ファイル（`meguriwm.lua`）の作成・編集・デバッグ・検証（`meguriwm config check`）を支援するスキルを [skills/meguriwm](skills/meguriwm/SKILL.md) に同梱しています。`hl.config` のオプション、キーバインド、ルール、アニメーション、Hyprland 設定からの移植などに必要なリファレンスやテンプレートが含まれています。

配置先としては `~/.config/meguriwm/skills/meguriwm` を推奨します（コピーまたはシンボリックリンク）。お使いのエージェントの設定に合わせて参照してください。

## ドキュメント

- [サービス（launchd エージェント）](docs/development/service.md)
- [Lua の設定](docs/development/config.md)
- [タイル配置](docs/development/tiling.md)
- [仮想ワークスペース](docs/development/workspace.md)
- [アニメーション](docs/development/animation.md)
- [ボーダー](docs/development/border.md)
- [Dock 注入の構成・復旧手順](docs/development/dock-injection.md)
- [観測パイプライン](docs/development/observation.md)
- [yabai 由来部分のライセンスと出典](third_party/yabai/README.md)
