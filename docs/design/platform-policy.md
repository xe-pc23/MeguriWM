# プラットフォーム方針: SIP の要件・SkyLight 優先

2026-11-14 決定。対象は macOS 26 / Apple silicon。

## 決定事項

1. **Dock ブリッジに必要な SIP の 3 項目を確認する。** Debugging Restrictions、NVRAM Protections、Boot-arg Restrictions の無効化と、カーネル引数 `-arm64e_preview_abi` を動作の前提にする。SIP が完全に無効な構成も利用できる。前提を満たさない環境では起動を拒否する。性能を落とした縮退モードは用意しない。
2. **SkyLight を AX より優先する。** WindowServer で読み書きできるものは SkyLight で扱う。経路は次の二つ。
   - 自プロセスの接続（T1）
   - Dock に注入したペイロード経由の接続（T2a）
   AX を使うのは、アプリ自身の協力が必要な操作と、SkyLight にまだ代わりが見つかっていない情報だけに限る。
3. **最初の開発では AX へのフォールバックを実装しない。** SkyLight の経路が失敗しても、AX で同じことをする代替経路は作らない。失敗はエラーとして記録し、観測できるようにする。
4. **T2b（Dock 内部関数のパッチ）は引き続き使わない。** OS のマイナー更新ごとにバイトパターンが変わるため（[実現可能性調査 §2](../research/hyprland-feasibility.md#2-meguriwm-が使える制御手段ティア)）。

この方針は、実現可能性調査 §2 の「SIP 有効の環境向けに、T2a が使えない場合のフォールバック（性能の落ちるモード）も用意しておく」を置き換える。

## 理由

| 観点 | AX | SkyLight | 出典 |
|---|---|---|---|
| 呼び出しの相手 | 対象アプリ（同期 IPC。アプリが応答しないと止まる） | WindowServer | — |
| 位置・サイズの読み取り | 1 枚ずつ。WindowServer の取得系と同様に負荷下で遅い | 20 枚を 1 往復で読んで p95 0.091ms | [PoC 1b](../research/poc-results.md) |
| 移動 | 806 通知まで 7.0ms | Dock 経由の `SLSMoveWindowWithGroup` で 0.6ms | [PoC 1b](../research/poc-results.md) |
| リサイズ | 807 通知まで 10.2ms。アプリ依存 | 見た目だけなら transform で即時（実サイズは変わらない） | [PoC 1b / 2](../research/poc-results.md) |
| 応答しないアプリの影響 | そのアプリのスレッドが最大でタイムアウトまで止まる | 影響しない | [observation.md](../development/observation.md) |

経路を一本に絞ると、検証とテストの対象も半分で済む。

## 役割分担

状態の凡例:
- **済**: 実装済み
- **確認済**: PoC で確認済み
- **候補**: 参考実装に使用例があるが、MeguriWM ではまだ検証していない
- **実装済・未検証**: 実装したが、実機ではまだ確かめていない
- **AX**: SkyLight に代わりが見つかるまで、または原理的に AX が必要

### 観測

M1.5 で fixture を使って検証し、移行した（[検証記録](../research/skylight-observation.md)）。

| 情報 | 経路 | 状態 | 備考 |
|---|---|---|---|
| 位置・サイズ・level・alpha・親・tags・attributes | `SLSWindowQueryWindows` + iterator でまとめ読みする | 済 | 第 3 引数は flags（下記） |
| 移動・リサイズ・重ね順・表示・破棄の通知 | `SLSRequestNotificationsForWindows` + 804/806/807/808/815/816 | 済 | どれも購読したウィンドウにしか届かない。level を通常に戻したときに届くのは 808 だけ |
| ウィンドウの発見 | 1325（Space へのウィンドウ追加。payload は `u64` Space ID + `u32` WID、購読不要）と、現在の Space の列挙 | 済 | 1326 は「Space から外れた」で、破棄とは限らない（背面のタブなど） |
| ウィンドウの列挙 | `SLSCopyWindowsWithOptionsAndTags`（owner 0、現在の Space、options 0x7） | 済 | `spaces` に NULL を渡すとクラッシュする。WindowServer 自身のウィンドウも返る |
| タイトル | `SLSWindowQueryWindows` の flags bit 0 + `SLSWindowIteratorCopyTitle`。発見時と、AX の `AXTitleChanged` を受けたときに読む | 済（変更の通知だけ AX） | 1322 はタイトルを変えても届かなかった。**画面収録の許可が必要**（ないと NULL。`kCGWindowName` と同じ） |
| 最小化・アプリを隠す・表示中か | tags の MINIATURIZED（bit 60）と HIDDEN（bit 39）、attributes の bit 1 | 済 | 815 は状態の変わらないウィンドウにも届くので、きっかけにだけ使う |
| 役割（標準 / 浮動 / それ以外） | tags の DOCUMENT・FLOATING・TILE_CAPABLE、level、親 | 済 | AX の subrole は、最小化中や隠したアプリのウィンドウで `AXDialog` に変わる |
| サイズ固定か | tags の TILE_CAPABLE（bit 57）で代用 | 済 | 制約の API（`SLSWindowIteratorGetConstraints`、`SLSPackagesGetWindowConstraints`）は、他アプリのウィンドウでは常に 0x0 を返す |
| ネイティブフルスクリーン | tags の FULL_SCREEN（bit 42） | 候補 | ユーザーの表示中の Space が切り替わるため、未検証 |
| 前面アプリ・キーウィンドウ | `SLPSGetKeyFocusProcess`、`_SLPSGetFrontProcess`。1334 / 1335 / 808 を起点に読み直す | 候補 | rift は「payload の対象は競合するので、まとめてから WindowServer に問い合わせる」としている。現状は AX と NSWorkspace |
| Space | `SLSManagedDisplayGetCurrentSpace`（済）、`SLSCopyManagedDisplaySpaces`、`SLSCopySpacesForWindows`。通知は 1401、1327 / 1328 | 一部済 | rift は 1329 を「不具合あり」として 1401 で代用している。1327 / 1328 は最小化のアニメーションでも届いた |
| アプリの起動・終了・隠す | NSWorkspace（公開 API。AX ではない） | 済 | SkyLight 化はしない |

### 操作（M2 以降）

M2 の実装と検証は [tiling.md](../development/tiling.md)、M3 のアニメーションは [animation.md](../development/animation.md) にある。

| 操作 | 経路 | 状態 |
|---|---|---|
| 移動 | Dock 経由の `SLSTransactionMoveWindowWithGroup` + `SLSTransactionCommit`（T2a）。IPC の `MOVE` で、まとめて 1 つの transaction にする。commit の後、Dock の接続の `SLSWindowQueryWindows` で読み戻し、動かなかったウィンドウにはサイズ変更を送らない | 済 |
| 実サイズの変更 | AX（アプリの再レイアウトが必要なため、原理的に AX）。アプリごとのスレッドで非同期に実行し、EUI は OFF にする。移動の直後は、サイズの前に AX で同じ位置を設定する（アプリが古い位置を基準に切り詰めるため） | 済（AX） |
| アニメーション中の見た目 | Dock 経由の `SLSTransactionSetWindowTransform`（T2a）。IPC の `UPDATE` で、移動（先）と transform（後）を 1 つの transaction にする。表示フレームごとに 1 回（`CADisplayLink`）。接続が閉じたら Dock が transform を戻す。alpha はまだ使わない | 済（transform） |
| 重ね順・raise | `SLSOrderWindow`（T2a） | 確認済 |
| フォーカス | `_SLPSSetFrontProcessWithOptions` + `SLPSPostEventRecordTo`（T1）。AX の raise は使わない | 実装済・未検証 |
| Space 間の移動 | `SLSBridgedMoveWindowsToManagedSpaceOperation` など（T1+） | 候補 |
| 閉じる・最小化・ネイティブフルスクリーン | AX（ボタンの押下や属性の設定） | AX |

移動は SkyLight で、実サイズの変更は AX で行う。どちらにも、もう一方の経路を代替として用意しない。

## M1 / M1.5 の実装への影響

- **不具合（確定、修正済み）: `SLSWindowQueryWindows` の第 3 引数は枚数ではなく flags だった。**
  - M1 の `meguri_sys::skylight::query_windows` は枚数を渡していたので、奇数枚のときにタイトル取得を要求していた。現在は 0 を渡している。タイトルが必要なときだけ `QUERY_TITLES`（1）を渡す。
  - yabai と glide は枚数として渡しており、rift は flags として扱っている。
  - 実測（2026-11-14、macOS 26.2、fixture のウィンドウ 2 枚と 1 枚）:

| 引数 | 返った枚数 | タイトル |
|---|---|---|
| 0 | 全数 | なし |
| 1 | 全数 | あり（fixture のタイトルと一致） |
| 2 | 全数 | なし |
| 3 | 全数 | あり |

  - 枚数を 0 にしても全ウィンドウが返るので、枚数を指定する引数ではない。2 枚程度では、flags の有無による所要時間の差は見られなかった（平均 0.01ms 前後）。
  - rift は「最初の Advance の前に `SLSWindowIteratorGetCount` で iterator を確定させる」としているが、200 回試して空の結果は再現しなかった。害がないので呼んでおく。
- **AX スレッドが担っていた観測の移行（M1.5 で実施）。**
  - 列挙・発見・破棄・最小化・種別・発見時のタイトルを SkyLight に置き換え、AX の経路は削除した。
  - そのため、AX が一時的に失敗しても、ウィンドウを見失わなくなった。初回同期も AX を待たない。
- **AX スレッドに残る役割。**
  - 観測: フォーカスと、タイトルが変わったことの通知。タイトルそのものは AX で読まず、通知を受けたコアが SkyLight から読み直す。
  - 操作: 実サイズの変更、閉じる・最小化など。
  - AX スレッドとコアスレッドの分離（AX をコアで呼ばない）は維持する。
- **起動時の前提チェック。** 常駐モードの起動前に、`doctor` と同じ前提（SIP、カーネル引数、競合 WM の不在）を確認し、満たさなければ終了する。`debug` コマンドも同じ扱いにする。
  - `run`（M2）は実装済み。`doctor` と同じ前提に加えて、アクセシビリティの許可と、このビルドの Dock ブリッジを確かめる。
  - `debug` は未実装。確かめるのはアクセシビリティの許可だけで、画面収録の許可がないときは、タイトルが取れないことを表示するだけにしている。
  - 画面収録の許可を前提に加えるかは、常駐モードを作るときに決める。

## SkyLight を使うときの注意

- **シグネチャは推測で、OS 更新で変わりうる。**
  - [zosoz の SkyLight 一覧](https://zosoz.org/apfelkern/privateframeworks/skylight/index.html)は、macOS 26.4.1 の dyld 共有キャッシュから作った網羅的なシンボル一覧（トピック別）。ただし多くのシンボルは「dlsym で解決できるが未解析」で、シグネチャはない。
  - そのため、シンボルの有無の確認に使い、シグネチャは参考実装と MeguriWM 自身のプローブで確かめる。
  - 例: 同サイトは `_SLPSSetFrontProcessWithOptions` を 26.4.1 で「absent」としている。一方、この Mac（26.2）の [`syms.txt`](../research/probes/syms.txt) にはある。
- **リンク方法。**
  - 必須のシンボルは直接リンクし、欠けていれば起動時に失敗させる。
  - 任意の機能に使うシンボルと `SLSWindowQueryKey…` などのデータシンボルは、`dlsym` で解決する（rift と同じ）。
  - OS を更新したら [`probes/symdump.c`](../research/probes/symdump.c) で、使っているシンボルの有無を確認する。
- **書き込みの成否は、戻り値ではなく読み戻しで確かめる。**
  - `SLSTransactionCommit` の戻り値は CGError ではない（2026-11-15、macOS 26.2。ポインタのような値が返る）。yabai は CGError と宣言しているが、戻り値は見ていない。
  - `SLSGetWindowBounds` は、移動を要求した接続から読むと、WindowServer が動かさなかったときでも、要求した位置を返す。実際の位置は `SLSWindowQueryWindows` と `CGWindowListCreateDescriptionFromArray` で読む（[probes/m2/readback.m](../research/probes/m2/readback.m)）。
- **通知コードの名前は参考実装によって違う。** 例えば 811 は、glide では `kCGSWindowCreated`、rift では `WindowLevelChanged` になっている。採用する前に、fixture で実際の意味と payload を確かめる。
- **検証の範囲。** fixture を使ったプローブで、自分のウィンドウだけを使って確かめる。ユーザーのウィンドウを操作して確かめることはしない。

## 参照

| 資料 | 版 | 主な参照箇所 |
|---|---|---|
| [zosoz.org SkyLight](https://zosoz.org/apfelkern/privateframeworks/skylight/index.html) | macOS 26.4.1 / SDK 26.4 | トピック別のシンボル一覧（Windows、Connections & notifications、Processes & activation、Transactions、Spaces） |
| rift（`/Users/heisannn/ghq/github.com/acsandmann/rift`） | b571fe7（2026-11-13） | `src/sys/skylight.rs`（通知コード一覧）、`src/sys/window_server.rs`（クエリ・iterator・タイトル）、`src/sys/window_notify.rs`（payload の解析）、`src/bin/rift.rs`（購読する通知） |
| glide | ce1593d | `src/sys/window_server.rs` |
| yabai | b2dc8b4 | `src/misc/extern.h`、`src/yabai.c`（通知の登録） |
