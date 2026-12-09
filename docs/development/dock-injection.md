# Dock 注入基盤

## 構成

| 部分 | 実装 | 役割 |
|---|---|---|
| 本体 / CLI | Rust / arm64 | Dock の探索、前提確認、成果物展開、注入の排他、IPC の型検証 |
| FFI ブリッジ | Objective-C / arm64 | NSRunningApplication、プロセスの起動時刻、Unix socket の peer 情報、flock |
| 注入ヘルパー | Objective-C + assembly / arm64e | `task_for_pid`、Mach スレッド生成、pthread 上の `dlopen` と起動関数呼び出し |
| Dock ペイロード | Objective-C / arm64e dylib | SkyLight 接続 ID の取得、Unix socket サーバー、診断・停止、管理対象プロセスのウィンドウの移動（M2） |

実装は `crates/meguri-dock`（Rust と `native/`）、CLI は `crates/meguriwm`。本体を root で起動する必要はない。`PreparedInjection::command()` が生成する sudo コマンドでヘルパーだけを昇格する。ScriptingAddition のインストール、yabai.osax のロード、launchd の設定、`defaults` / NVRAM の変更は行わない（ログインユーザーの LaunchAgent を置くのは、明示的に `meguriwm service` を使ったときだけ。[service.md](service.md)）。

## 注入の流れ

1. macOS 26、[SIP の前提条件](../../README.md#前提条件)、稼働中のカーネル引数、競合 WM の不在を確認する。NSRunningApplication からログインユーザーの Dock を取得し、PID・UID・起動時刻を保持する。
2. 埋め込んだヘルパーと dylib を `/tmp/meguriwm-<uid>/<build-id>/` に展開する。ディレクトリは 0700、ヘルパーは 0700、dylib は 0600。キャッシュは所有者・モード・実体のバイト列を照合し、一時ファイルから rename して公開する。
3. ユーザーごとの `inject.lock` を取得し、Dock の同一性を再確認する。同じビルドのサーバーへ接続できれば、そのまま返す。別ビルドなら明示的な停止を要求する。停止したソケットの残骸だけを削除する。
4. ヘルパーは実行ファイルが `/System/Library/CoreServices/Dock.app/Contents/MacOS/Dock` であり、PID・UID・起動時刻が要求と一致することを検証する。payload の実在・所有者・書き込み権限も検証してから `task_for_pid` を呼ぶ。
5. コピーした位置独立の bootstrap が `pthread_create_from_mach_thread` を呼ぶ。pthread は自身を detach し、`dlopen` → `dlsym("meguri_dock_start")` → 起動関数の順に実行する。パスはコードとは別領域に格納し、`PATH_MAX` 内で扱う。
6. ヘルパーは実際の起動結果を待つ。失敗時は `dlerror` / 起動エラーコードを報告する。Mach スレッドを停止し、pthread の PC が bootstrap を抜けたことを確認してリモート領域を解放する。別プロセスの PC は SDK の `ptrauth_strip` マクロで署名を除いて範囲比較し、ローカルの鍵では認証しない。完了を確認できない場合はコード・データを保持し、実行中のコードを解放しない。
7. Rust 側が IPC の peer と HELLO 応答を検証してから成功を返す。注入中に Dock の同一性が変わった場合は失敗として返す。

constructor による暗黙の起動は行わない。`meguri_dock_start()` は冪等であり、停止後に `dlopen` が同じイメージを返しても、再度サーバーを起動できる。dylib のアンロードは行わず、Dock 終了時に OS が回収する。

ビルド ID は native ソース・ビルドスクリプト・パッケージバージョンから生成する互換性識別子で、暗号学的な署名ではない。実行時のキャッシュ検証には埋め込み済み成果物とのバイト比較を使う。この仕組みはログインユーザーが信頼してビルドしたコードを、そのユーザーの Dock に読み込ませるためのものである。

## IPC

ソケットは `/tmp/meguriwm-<uid>/dock-<pid>.sock`、0600。同じ UID のクライアントだけを受け入れる。Rust 側では `getpeereid` と `LOCAL_PEERPID`、`proc_pidinfo` によってサーバーの UID・PID・起動時刻を照合する。HELLO 内の同一性も一致しなければ拒否する。

| ヘッダー項目 | バイト数 |
|---|---:|
| magic `MGRD` | 4 |
| protocol version `1` | 2 |
| opcode（応答は `0x8000` を OR） | 2 |
| request ID | 8 |
| body length | 4 |
| status | 4 |

すべて big-endian。構造体のメモリ表現を転送しない。浮動小数点数は IEEE 754 のビット列（8 bytes）で送る。要求の body は opcode ごとに上限があり、`HELLO` と `STOP` は長さ 0 のみ。応答の opcode・ID・version・status・正確な body 長を検証する。

- `HELLO (1)`: 応答は 56 bytes。PID / UID / SkyLight main connection ID / capabilities（各4）、起動時刻（8）、build ID（32）。
  - capabilities bit 0: SkyLight 接続を取得できた
  - capabilities bit 1: 移動に使う SkyLight の関数をすべて解決できた。`MOVE` はこれが立つときだけ使える。必要な関数は次の 13 個。
    - 移動: `SLSGetWindowOwner`、`SLSConnectionGetPID`、`SLSMoveWindowWithGroup`、`SLSTransactionCreate`、`SLSTransactionMoveWindowWithGroup`、`SLSTransactionCommit`、`SLSReassociateWindowsSpacesByGeometry`
    - 読み戻し: `SLSWindowQueryWindows`、`SLSWindowQueryResultCopyWindows`、`SLSWindowIteratorGetCount`、`SLSWindowIteratorAdvance`、`SLSWindowIteratorGetWindowID`、`SLSWindowIteratorGetBounds`
  - capabilities bit 2: bit 1 に加えて `SLSTransactionSetWindowTransform` と `SLSTransactionOrderWindow` を解決できた。`UPDATE` はこれが立つときだけ使える。
  - capabilities bit 3: bit 2 に加えて `SLSTransactionSetWindowSystemAlpha` を解決できた。`UPDATE` の ALPHA はこれが立つときだけ使える。
  - capabilities bit 4: bit 2 に加えて `SLSTransactionSetWindowSubLevel` を解決できた。`UPDATE` の SUBLEVEL はこれが立つときだけ使える。
  - capabilities bit 5: bit 2 に加えて `SLSAddWindowToWindowOrderingGroup` を解決できた。`UPDATE` の GROUP はこれが立つときだけ使える。
  - capabilities bit 6: bit 2 に加えて `SLSGetWindowTags`、`SLSSetWindowTags`、`SLSClearWindowTags` を解決できた。`UPDATE` の SHADOW はこれが立つときだけ使える。
  - capabilities bit 7（`MG_CAP_CLIP`、128）: bit 2 に加えて `SLSTransactionSetWindowGlobalClipShape`、`CGSNewRegionWithRect`、`CGSNewRegionWithRectList` を解決できた。`UPDATE` の CLIP・UNCLIP・TRANSLATE・FILL・BELOW はこれが立つときだけ使える（Rust 側は `DockInfo::can_clip`）。シグネチャは [resize-clip のプローブ](../research/probes/resize-clip/README.md) の `abi.h` と同じで、macOS 26.2 の先頭命令から読んだ推定である。立たないのは、同じビルドの payload がこの 3 つのどれかを解決できなかったとき（別の macOS）だけである。
- `STOP (2)`: body なし。応答後に全クライアントと listener を閉じ、自身が作ったソケットを inode の照合後に削除する。
- `MANAGE (3)`: body は、件数（4）と pid（各4、最大 64）。この接続が動かしてよいプロセスを置き換える。接続した直後は空で、何も動かせない。Dock 自身の pid と 0 以下の pid があれば、全体を拒否する。応答の body はない。
- `MOVE (4)`: body は、flags（4）、件数（4、1〜256）、各ウィンドウの wid（4）・x（8）・y（8）。座標はグローバルの左上原点。
  - 各ウィンドウについて、`SLSGetWindowOwner` と `SLSConnectionGetPID` で所有者を調べ、`MANAGE` で受け取った pid のものだけを動かす。確かめた wid は接続ごとに 512 件まで覚える（`MANAGE` で消える）。
  - 既定では、全件を 1 つの `SLSTransaction` に入れ（`SLSTransactionMoveWindowWithGroup`）、最後に 1 回 commit する。flags bit 0（DIRECT）では、1 枚ずつ `SLSMoveWindowWithGroup` を呼ぶ。
  - flags bit 2（VERIFY）では、移動の後に、動かしたウィンドウを同じ接続の `SLSWindowQueryWindows` 1 回でまとめて読み戻す。新しい左上から 1pt より離れていたウィンドウと、読めなかったウィンドウ（消えた、問い合わせが失敗した）は、2（未適用）にする。
  - flags bit 1（REASSOCIATE）では、移動したウィンドウを `SLSReassociateWindowsSpacesByGeometry` に渡す。VERIFY のときは、未適用のウィンドウを除く。
  - 応答の body は、件数（4）と、各ウィンドウの状態（各4）。0 は移動、1 は拒否（管理外、所有者が取れない、座標が有限でない）、2 は未適用（VERIFY のときだけ）、それ以外は DIRECT のときの CGError（1000 以上）。
  - transaction の経路は失敗を返さない。`SLSTransactionMoveWindowWithGroup` は戻り値がなく、`SLSTransactionCommit` の戻り値は CGError ではなかった（ポインタのような値。2026-11-15、macOS 26.2）。そのため、VERIFY がなければ、WindowServer が動かせなかったウィンドウも 0（移動）になる。`run` は常に VERIFY を付ける。
  - 読み戻しに `SLSGetWindowBounds` は使えない。移動を要求した接続で読むと、WindowServer が動かさなかったときでも、要求した位置を返す。`SLSWindowQueryWindows` と `CGWindowListCreateDescriptionFromArray` は、実際の位置を返す（[probes/m2/readback.m](../research/probes/m2/readback.m)）。
- `UPDATE (5)`: ウィンドウを動かし、見た目（transform）を変える。アニメーションに使う（[animation.md](animation.md)）。body は、flags（4、VERIFY だけ）、件数（4、1〜256）、各ウィンドウ 112 bytes。各ウィンドウは、wid（4）、操作（4）、上に置くウィンドウ（4）、新しい左上の x・y、見せる矩形の x・y・幅・高さ（各 8）、alpha（4、IEEE 754 の単精度のビット列。ALPHA のときだけ読む）、sublevel（4、符号付き。SUBLEVEL のときだけ読む）、クリップの矩形の x・y・幅・高さ（各 8、オフセット 68）、radius（4、単精度、オフセット 100）、scale（4、単精度、オフセット 104）、anchor（4、オフセット 108）。クリップの矩形・radius・scale は CLIP のときだけ、anchor は TRANSLATE のときだけ意味を持つ（anchor の未知の bit はいつも拒否する）。応答は `MOVE` と同じ。body の上限は `8 + 256 × 112 = 28 680` bytes。
  - 項目は 68 bytes から 112 bytes に広げたが、`MG_PROTOCOL_VERSION` は 1 のままにした。meguriwm と payload は一緒にビルドされ、`bridge::check` が build ID の一致を求めるので、項目の大きさの変更は build ID で守られる（SUBLEVEL で 68 bytes にしたときも version は上げていない）。version を上げると、古いブリッジに対して HELLO の段階で落ち、build ID の違いという分かりやすいエラーが出なくなる。
  - 操作は bit の組み合わせ。MOVE（1）は新しい左上へ動かす。SHOW（2）は、bounds を変えずに、見せる矩形に表示する。RESET（4）は、今の位置の transform（`[1 0 0 1 | -x -y]`）に戻す。ABOVE（8）は、上に置くウィンドウ（0 は不可）のすぐ上に、そのウィンドウ自身の level で出す。OUT（16）は画面から外す。RAISE（32）は、ウィンドウをその level の最前面へ出す（`SLSTransactionOrderWindow(tx, wid, 1, 0)`）。ABOVE と OUT は、クライアントの代役（[animation.md](animation.md#代役)）を、それが覆うウィンドウの変更と同じ transaction で出し入れするためにある。ABOVE は単独でも使え、そのときは transform を変えずに並べ替えるだけになる（前面へ出したウィンドウのすぐ上へボーダーを付けていく）。RAISE は、移動のドラッグで持ち上げたウィンドウを前面へ出すためにある（[tiling.md](tiling.md#マウスでの移動)）。ALPHA（64）は、ウィンドウの system alpha（WindowServer が持つ alpha。アプリが設定する alpha とは別の値）を、alpha の値（0〜1）にする。SHOW と組み合わせた ALPHA は、ワークスペースの切り替えで、ウィンドウをフェードさせながら動かすためにある（[workspace.md](workspace.md#切り替えのアニメーション)）。単独の ALPHA は、ウィンドウがふだん持つ alpha（休む alpha）を決め、今の system alpha もその値にする。フォーカスしていないウィンドウの不透明度（`decoration.inactive_opacity`、[config.md](config.md#設定値)）のためにある。ALPHA は SHOW と組み合わせて（MOVE は付けてもよい）か、単独でだけ使える。RESET は MOVE・SHOW と組み合わせない。ABOVE は RESET と組み合わせない（SHOW と MOVE は付けてもよい）。OUT は RESET | OUT としてだけ、RAISE は単独でだけ使える。SUBLEVEL（128）は、ウィンドウの sublevel を、エントリの sublevel にする（`SLSTransactionSetWindowSubLevel`）。どの操作とも組み合わせられ、単独でも使える（上の制限は、SUBLEVEL を除いた残りに対して見る）。GROUP（256）は、ウィンドウを、上に置くウィンドウ（0 は不可）の ordering group に、その直上として入れる（`SLSAddWindowToWindowOrderingGroup(cid, 上に置くウィンドウ, wid, 1)`）。GROUP は単独でだけ（SUBLEVEL も付けずに）使える。SHADOW（512）は、上に置くウィンドウの欄が 1 ならウィンドウの影を消し、0 なら戻す（tags の bit 3。下）。SHADOW も単独でだけ使える。操作が 0、未知の bit、これら以外の組み合わせ、上に置くウィンドウが 0 の ABOVE と GROUP、その欄が 0 と 1 以外の SHADOW は、要求全体をエラーにして切断する。
  - sublevel は、同じ level のウィンドウどうしの前後を決める。sublevel の低いウィンドウは、前面へ出されても（クリック、フォーカス、RAISE）、同じ level で sublevel の高いウィンドウより前には出ない。level は sublevel より強い（level 3 のウィンドウは、sublevel 30 の level 0 のウィンドウより前にある）。sublevel を変えたウィンドウは、新しい sublevel の最前面へ行く。画面にないウィンドウは、sublevel を変えても画面に出ない。sublevel の違うウィンドウの直上へ ABOVE しても、sublevel は移らない（ボーダーや代役は、ウィンドウと同じ sublevel にしてから重ねる）。以上は、このプロセスのウィンドウで確かめた（2026-11-15、macOS 26.2）。ほかのアプリのウィンドウでも、Dock から付けた sublevel は同じように効き、前面へ出されても保たれる（下の「sublevel の実機確認」）。
  - SUBLEVEL は、`MOVE` と同じく管理対象のプロセスのウィンドウだけに効く。組み合わせた操作によらない（別の場所に見せたウィンドウの RESET は、所有者が管理対象から外れた後も受け付けるが、RESET | SUBLEVEL は受け付けない）。ただし、この接続が 0 以外の sublevel にしたウィンドウを 0 に戻すことは、所有者が管理対象から外れた後も受け付ける。SUBLEVEL だけのエントリは、ウィンドウを読まない。組み合わせた操作が 2（未適用）になったエントリ（画面にないウィンドウの RAISE、大きさを読めないウィンドウの SHOW や RESET）は、sublevel も変えない。
  - 1 つの要求に同じウィンドウのエントリが複数あるときは、エントリの順に入れ、最後のものが残る（覚えるかどうかも、最後のもので決まる）。
  - 接続ごとに、0 以外の sublevel にしたウィンドウを 512 件まで覚える（0 に戻すと忘れる）。いっぱいのときは、覚えているウィンドウを `SLSWindowQueryWindows` で読み（読めなかったものは、もう一度だけ読む）、なくなったものを忘れてから、まだいっぱいなら 1（拒否）にする。読み直すのは 1 つの要求で 1 回までにする。**接続が閉じたら、覚えているウィンドウをすべて sublevel 0 に戻す**（1 つの transaction）。
  - MOVE・SHOW・RAISE は、`MOVE` と同じく管理対象のプロセスのウィンドウだけに効く。RESET（RESET | OUT も）は、この接続が SHOW したウィンドウなら、所有者が管理対象から外れた後も受け付ける。
  - ABOVE と OUT は、さらに、接続してきたプロセス自身のウィンドウにだけ効く。ほかのウィンドウは 1（拒否）にする。接続してきたプロセスの pid は、接続を受け付けたときに `LOCAL_PEERPID` で読む。管理対象のアプリのウィンドウを、画面から外したり並べ替えたりはできない。
  - SHOW・RESET・RAISE のウィンドウは、`SLSWindowQueryWindows` 1 回でまとめて読む。そこに現れなかったウィンドウだけを、もう 1 回読む（応答が、まだあるウィンドウを落とすことがあるため）。2 回とも現れなかったウィンドウと、大きさが 0 のウィンドウは 2（未適用）にする。RAISE は大きさを見ない代わりに、読んだ属性（`SLSWindowIteratorGetAttributes`）で画面上にある（bit 1）ときだけ適用し、ないときは 2（未適用）にする。最小化した、アプリごと隠した、画面から外したウィンドウを、前面へ出すつもりで画面に戻さないためである（並べ替えは、画面にないウィンドウを画面に出す）。SHOW の矩形の幅・高さが正の有限値でなければ 1（拒否）にする。
  - 「消えたか」の判定に `SLSGetWindowOwner` は使えない。別の接続が transform を設定したウィンドウは、所有者が解放した後も、200ms たっても所有者を返し続けた（テスト用のホストで確認。2026-11-15、macOS 26.2）。どの接続も触っていないウィンドウなら、解放の直後からエラー 1000 を返す。
  - ALPHA の値が 0〜1 の有限値でなければ 1（拒否）にする。ALPHA は transform と同じ段で transaction に入れる（`SLSTransactionSetWindowSystemAlpha`）。SHOW と ALPHA を受けたウィンドウ（フェード中のウィンドウ）は、見せたウィンドウとは別に覚えておき、RESET が適用されたときに休む alpha（なければ 1）へ戻す。SHOW と ALPHA で system alpha を変えたのでなければ、RESET は alpha に触らない。単独の ALPHA は、管理対象のウィンドウにだけ受け付け、1 以外の値を、接続ごとに 512 のウィンドウまで覚える（1 は忘れる）。埋まったら、2 回続けて読めないウィンドウを消えたものとして外し、外しても空かなければ 1（拒否）にする。単独の ALPHA は今の system alpha もその値にするが、フェード中のウィンドウには値を覚えるだけにし、フェードを終える RESET で当てる（すぐ当てると、次のフレームまでその値で見える）。1 以外を覚えているウィンドウには、所有者を管理対象から外した後も 1 を受け付ける（範囲外に出たアプリのウィンドウを戻すため）。接続が閉じたら、フェード中のウィンドウと、休む alpha を覚えているウィンドウの system alpha を 1 に戻す。これは読み取りを待たずに transaction に入れる（読み取りがウィンドウを見落としても、透けたまま残らない）。読み取りが 2 回とも見落として、見せたウィンドウの記録から外れたウィンドウも、alpha の記録には残る（まだあるかもしれない）。そのウィンドウの RESET は受け付ける。フェードの alpha の記録は 256 まで持ち、埋まったら、2 回続けて読めないウィンドウを消えたものとして外す。外しても空かなければ 1（拒否）にする。
  - SHOW の transform は `[sx 0 0 sy | -vx·sx -vy·sy]`。sx・sy は、読んだ実際の幅・高さを矩形の幅・高さで割った値である。transform は画面の点をウィンドウ内の点に写すので、ウィンドウの実際の左上には依らない。
  - GROUP は、ボーダー（クライアント自身のウィンドウ）を、それが囲むウィンドウと一緒に重ねさせるためにある（[border.md](border.md#作る重ねる)）。ウィンドウはクライアント自身のプロセスのもの、上に置くウィンドウはクライアントとは別の、管理対象のプロセスのものでなければ 1（拒否）にする。meguriwm は自分の pid も管理対象に入れるので、別のプロセスに限らないと、自分のウィンドウを自分の別のウィンドウや、そのウィンドウ自身のグループに入れられてしまう。同じプロセスのウィンドウどうしのグループや、輪になったグループを WindowServer がどう扱うかは確かめていない。Dock が固まるとセッションごと落ちるので、入れさせない。GROUP は transaction には入れず、commit の後に呼び、その戻り値（WindowServer のエラー）をそのまま状態にする。ほかのプロセスのウィンドウを入れられるのは Dock の接続だけで、ボーダーの接続から呼んでも 0 が返るだけで効かなかった。入れたウィンドウは、画面から外してもグループに残る。接続が閉じても外さない（ボーダーは、クライアントのプロセスと一緒に消える）。
  - SHADOW は、`decoration.shadow.enabled` とルールの `no_shadow`（[config.md](config.md#設定値)）のためにある。影は、ウィンドウの tags の bit 3 で消える（[PoC 1](../research/poc-results.md) の 1-6。`SLSSetWindowShadowProperties` では、ほかのプロセスのウィンドウの影は変わらなかった）。影を消すのは管理対象のウィンドウだけで、消す前に `SLSGetWindowTags` で bit 3 を読み、もう立っている（アプリが影なしで描いている）ウィンドウは何もせず覚えもしない（0 を返す）。読めなければ、そのエラーを状態にする。消したウィンドウは、接続ごとに 512 件まで覚える。いっぱいのときは、sublevel と同じく、なくなったウィンドウを忘れてから、まだいっぱいなら 1（拒否）にする。影を戻す（bit 3 を下ろす）のは、この接続が消したウィンドウだけで、所有者が管理対象から外れた後も受け付ける。覚えていないウィンドウへの「戻す」は、管理対象なら何もせず 0、そうでなければ 1（拒否）にする。tags は transaction には入れず、commit の後に、エントリの順に `SLSSetWindowTags` / `SLSClearWindowTags` で変え、その戻り値（WindowServer のエラー）を状態にする。**接続が閉じたら、覚えているウィンドウの bit 3 をすべて下ろす**（なくなったウィンドウはエラーを返すだけ）。テスト用のホスト（Dock でないプロセス）からは、ほかのプロセスのウィンドウの tags は変わらない。自分のウィンドウの tags さえ、自分の接続から変えられなかった（2026-11-18、macOS 26.2。`SLSSetWindowTags` は 0 を返すが、読み直すと立っていない）。
  - CLIP（1024）・UNCLIP（2048）・TRANSLATE（4096）・FILL（8192）・BELOW（16384）は、リサイズを拡縮せずに見せるためにある（[non-stretch-resize.md](../design/non-stretch-resize.md)）。どれも bit 7 が要る。
    - CLIP は、ウィンドウの GlobalClip（`SLSTransactionSetWindowGlobalClipShape`）を、クリップの矩形と radius の region にする。座標はグローバルの左上原点の画面座標で、WindowServer は transform を適用した後の画面で切る。矩形はすべて有限で幅・高さが正（座標と幅・高さの絶対値は 1e7 以下）、radius は有限で 0 以上、scale は有限で 1〜4 でなければ 1（拒否）にする。単独でも、MOVE・SHOW・ALPHA（SHOW 付きのフェード）・ABOVE・BELOW・TRANSLATE・SUBLEVEL と一緒でも使える。RESET・RAISE・GROUP・SHADOW とは組み合わせない。単独の ALPHA（休む alpha）とも組み合わせない。
    - UNCLIP は GlobalClip を NULL に戻す（空の region はウィンドウ全体を隠すので使わない）。CLIP と同時には立てない。ほかの組み合わせは CLIP と同じ。この接続がクリップしたウィンドウでなければ、何もしない。
    - RESET（RESET | OUT も）は、この接続がクリップしたウィンドウなら、同じ transaction でクリップも外す。エピソードの終わりのフレームを 1 項目で済ませるためである。Rust の `Show::Reset` と `Show::Away` がこれに当たる。
    - TRANSLATE は、SHOW の transform を平行移動だけにする（sx = sy = 1）。transaction の前に読んだ bounds `b` と見せる矩形 `v` から、`x0 = (anchor & RIGHT(1)) ? v.x + v.w - b.w : v.x`、`y0 = (anchor & BOTTOM(2)) ? v.y + v.h - b.h : v.y` とし、transform は `[1 0 0 1 | -x0 -y0]` になる。SHOW と一緒のときだけ使える（ALPHA のフェード、ABOVE・BELOW 付きの SHOW にも付けられる）。
    - FILL は TRANSLATE の修飾で、`b` が `v` より小さい軸だけ、`v` に合うまで引き伸ばす（その軸は sx = b.w / v.w、x0 = v.x で、anchor を使わない）。縮めることはない。TRANSLATE と一緒のときだけ使える。meguriwm が読んだ bounds はアプリのリサイズの分だけ古いので、Dock がその場の bounds で決める。
    - BELOW は、上に置くウィンドウ（0 は不可）のすぐ下に出す（`SLSTransactionOrderWindow(tx, wid, -1, above)`）。背景板のためにある。ABOVE・RESET・OUT・RAISE・GROUP・SHADOW とは組み合わせない。SHOW を付けても、単独でも使える。
    - 許す相手: CLIP は、管理対象のプロセスのウィンドウか、接続してきたプロセス自身のウィンドウ（代役と背景板）。UNCLIP は、この接続がクリップしたウィンドウなら所有者が管理対象から外れた後も受け付け、それ以外は管理対象のウィンドウだけ。BELOW は ABOVE と同じく、接続してきたプロセス自身のウィンドウだけで、ほかは 1（拒否）にする。
    - クリップしたウィンドウは、接続ごとに `MG_MAX_CLIPPED`（256）件まで覚える。CLIP は transaction の前に枠を取り（いっぱいなら、ほかの記録と同じく、なくなったウィンドウを忘れてから、まだいっぱいなら 1（拒否））、UNCLIP と、クリップを外す RESET で忘れる。
    - region は transaction の前に作り、commit の後に解放する。radius が 0 なら `CGSNewRegionWithRect`。そうでなければ、矩形をまず画素の境まで広げ、角 1 つを `n = min(ceil(r × scale), MG_CLIP_MAX_ROWS (64))` 段に分けて（r は `min(w, h) / 2` までに収める）、上の n 段、中央の 1 枚、下の n 段（上下を反転）を `CGSNewRegionWithRectList` に渡す。段 i の左右の削り幅は、段の中央で弧が切る幅 `r - sqrt(r² - (r - (i + 0.5) r / n)²)` で、削り幅と段の境は 1/scale pt に丸める。WindowServer は端数のある矩形を外側の画素の境へ広げるので、丸めておかないと段が 1px 太る。矩形は最大 129 枚（`MG_CLIP_MAX_RECTS`）。計算は `native/clip.h` にあり、テスト用のホストからも呼ぶ。region を作れなかった項目は適用せず、そのエラーを状態にする。
  - 全件を 1 つの transaction に入れる。移動をすべて先に、transform を次に、クリップをその次に、sublevel をその次に、ABOVE・BELOW・OUT・RAISE を最後に入れる。移動は transform もずらすため、逆にすると、見せる位置がずれる。クリップは transform を適用した後で切るが、同じ commit で見えるので、transform との順はどちらでもよい。クリップは項目の順に入れ、同じウィンドウの最後の項目が残る。sublevel を重ね順より先にするのは、ABOVE が同じ sublevel の中でだけ効くためである。並べ替えは要求の順に入れるので、RAISE したウィンドウの後に、その上へ ABOVE するボーダーを置けば、ボーダーはウィンドウのすぐ上に残る。commit の後、VERIFY なら移動を `MOVE` と同じく読み戻す。
  - RESET の transform は、transaction の前に読んだ位置から作る。読んでから commit までにウィンドウが動くと（アプリが動かしたなど）、その移動が transform もずらすので、古い位置の transform が残ってしまう。そのため、commit の後に RESET したウィンドウをもう 1 回読み、位置が変わっていたものだけ、新しい位置の transform を設定し直す（もう 1 つの transaction）。
  - TRANSLATE の transform も、transaction の前に読んだ大きさから作る。左・上のアンカーなら、アプリがその間にリサイズしても左上は動かないのでずれない。右・下のアンカーと FILL では、大きさの変わった分だけずれる。そのため、commit の後に、右・下のアンカーか FILL の TRANSLATE で、そのウィンドウの要求の中で最後の transform になった項目だけをもう 1 回読み、大きさが読んだときから変わっていたものだけ、新しい大きさで transform を作り直す（`redo_shifted`、もう 1 つの transaction。RESET のやり直しの後）。
  - 接続ごとに、SHOW して RESET していないウィンドウを 256 件まで覚える。それを超える SHOW は 1（拒否）にする。RESET が適用されるか、上の 2 回の読み取りでウィンドウが消えたとわかると、枠が空く。**接続が閉じたら、覚えているウィンドウをすべて、その時点の位置の transform に戻す**（1 つの transaction。上と同じく、commit の後にもう 1 回読んで直す）。クライアントが異常終了しても、ウィンドウが別の場所に見えたまま残らない。
  - **接続が閉じたら、クリップしたウィンドウもすべて、その transaction（`restore_shown`）の中で GlobalClip を NULL に戻す。** alpha と同じく読み取りを待たずに入れるので、読み取りが見落としたウィンドウも外れる（消えたウィンドウには何も起きない）。`dock stop` も全クライアントを閉じるので、そのときも外す。
  - Dock の接続で付けたクリップは、WindowServer の `WSConnectionTrackOverrideImpl` に登録され、Dock の SkyLight 接続が切れると WindowServer が外す（逆アセンブルで読んだこと。[non-stretch-resize.md](../design/non-stretch-resize.md) の §0）。Dock が落ちたときは、payload の代わりに WindowServer が外す。transform が戻らないのは、今までと同じ既知の課題である。

**クライアントの制限は uid だけである。** 同じユーザーのプロセスなら、アクセシビリティの許可がなくても接続し、任意の pid を `MANAGE` して、そのウィンドウを動かせる（TCC を経由しない）。`--manage` や `--exclude` による絞り込みは、meguriwm 自身の動作を制限するもので、ブリッジの利用者を制限するものではない。対策（`LOCAL_PEERTOKEN` によるクライアントのコード署名の確認など）は未定。

サーバーは非ブロッキング I/O と `poll` を使い、最大8接続を持つ。要求の途中（ヘッダーや body の一部だけ届いた、または応答を読み切っていない）で 3 秒止まったクライアントは切断する。要求の合間で待っているクライアントは切断しない（`run` は接続を保ったまま使う）。部分的な要求を保持したクライアントがいても他のクライアントを処理する。不正な magic / version / 長さ / opcode / body にはエラー応答後に切断する。Objective-C の例外は捕まえて `FAILED (4)` を返す。Rust の I/O タイムアウトは2秒。長時間保持した `DockClient` が切断された場合は再接続する。

ソケットは、まず `dock-<pid>.sock.new` に bind して listen し、それから `renamex_np(…, RENAME_EXCL)` で正式な名前にする。名前が見えた時点で接続を受け付けられるため、再起動の直後に `ECONNREFUSED` にならない。

`DockBridge::ensure_injected()` はバージョン・ビルド一致を要求する。`DockBridge::status()` / `stop()` は同じプロトコルの旧ビルドも扱うため、更新前のサーバーを停止できる。将来 protocol version を変更する場合は移行手順も更新する。

## 利用方法

```rust,no_run
use meguri_dock::{DockBridge, Result, SudoMode};

fn main() -> Result<()> {
    let mut dock = DockBridge::ensure_injected(SudoMode::Interactive)?;
    let info = dock.info()?;
    println!("Dock {} / SkyLight {}", info.process.pid, info.skylight_connection);
    DockBridge::stop()?;
    Ok(())
}
```

`cargo run -- dock prepare` は対象の同一性と展開先だけを表示し、注入しない。自動化で必要な場合は `dock inject --sudo-stdin` により sudo の `-S -p ''` を使える。パスワードは sudo が標準入力から受け取り、Rust 側は読み取り・保存しない。

## 停止・Dock 再起動・復旧

通常は `cargo run -- dock stop` で停止する。dylib が残った同じ Dock に対して `dock inject` を実行すると、明示的な起動関数を再度呼ぶ。root ヘルパーをもう一度実行するため sudo は必要。

Dock が再起動した場合は、`cargo run -- doctor` で新 PID と前提を確認し、`dock inject` を実行する。各操作で現在の Dock を探索し、古い PID / 起動時刻は再利用しない。Dock 再起動を監視する常駐サービスは含めていない。突然の終了では旧 PID のソケットが残る場合があるが、新 PID の接続には使わない。旧 PID のソケットを一括削除する GC は未実装。同じ PID の停止済みソケットは、注入時に接続不能と所有者を確認して削除する。

完全に dylib を除去する場合や IPC 応答不能の場合は、Dock の PID を確認したうえで、その PID だけに TERM を送る。Dock は launchd によって再起動される。例:

```sh
pgrep -x Dock
# 上で確認した PID だけを指定する
kill -TERM <確認したDockのPID>
pgrep -x Dock
cargo run -- doctor
```

再起動しない場合は `open -a Dock` で起動し、PID を再確認する。`killall` は使用しない。

ペイロードが変えるのは、管理対象のウィンドウの位置、transform、system alpha、重ね順、sublevel、影（tags の bit 3）、GlobalClip と、クライアント自身のウィンドウを入れる、管理対象のウィンドウの ordering group だけである。位置は、動かしたまま残る。transform、system alpha、sublevel、影、GlobalClip は、接続が閉じたときに、その接続が別の場所に見せたウィンドウ、休む alpha を 1 以外にしたウィンドウ、0 以外の sublevel にしたウィンドウ、影を消したウィンドウと、クリップしたウィンドウを元に戻す（`UPDATE` を参照。system alpha は 1 に、sublevel は 0 に、GlobalClip は NULL に戻し、影を戻す）。`dock stop` は全クライアントを閉じるので、そのときも戻す。アプリが設定する alpha と、明度は変えない。Dock 自体が落ちたときに transform、system alpha、sublevel、影が戻るかは、確かめていない。GlobalClip は、逆アセンブルによれば WindowServer が Dock の接続とともに外す（`WSConnectionTrackOverrideImpl`）。実機では `examples/clip.rs --sigterm-dock` で確かめる。

## 自動テスト

`cargo test` はプロトコルの境界検証と、専用の arm64e プロセスに読み込んだ実ペイロードを使う統合テストを実行する。Rust / Objective-C 間の HELLO、peer 不一致の拒否、不正・分割ヘッダー、遅延クライアントとの並行処理、停止時の切断・ソケット除去、同じイメージの再起動、非 Dock プロセスへの注入拒否を確認する。別の discriminator で署名した PC の読み取りと、8スレッドによるキャッシュの同時公開も検証する。

`MANAGE` / `MOVE` は、テスト自身が作った SkyLight ウィンドウ（画面には出さない）で確かめる。

- 管理外のプロセスのウィンドウは拒否され、管理したプロセスのものは所有者の確認を通る。
- NaN の座標は拒否される。
- Dock 自身の pid を `MANAGE` するとエラーになり、切断される。
- 長さの合わない body はエラーになり、切断される。上限を超える body の宣言も拒否される。
- 何回かに分けて届いた body も組み立てられる。
- 要求の合間で待つクライアントは 3 秒を過ぎても切断されず、要求の途中で止まったクライアントは切断される。
- `MANAGE` で置き換えると、それまでに確認したウィンドウの記憶も消え、前の pid のウィンドウは拒否される。
- 境界値: 256 件の `MOVE` は通り、257 件は拒否される。64 件の `MANAGE` は通り、65 件は拒否される。
- 9 本目の接続はすぐに閉じられ、1 本閉じると新しい接続を受け付ける。
- VERIFY 付きの移動の状態は、テストプロセスが問い合わせで読んだ実際の位置と一致する。テスト用のホストは Dock ではないので、WindowServer はその移動を適用しない。そのため、transaction でも DIRECT でも 2（未適用）になる。移動できた場合の一致は、実際の Dock で `move_resize` が確かめる（下記）。
- 未知の flags（bit 3）は拒否される。
- `UPDATE`: 接続した直後は何も管理していないので拒否される。大きさ 0 の矩形と NaN の座標は拒否される。VERIFY 付きの移動は、テスト用のホストでは 2（未適用）になる。SHOW したウィンドウは、所有者を管理対象から外した後も RESET でき、RESET した後は（もう見せていないので）拒否される。消えたウィンドウは 2（未適用）。RESET と移動の組み合わせ、操作 0、未知の操作、RESET と ABOVE・OUT と ABOVE の組み合わせ、RESET | OUT 以外の OUT（OUT だけ、SHOW | OUT、MOVE | RESET | OUT）、ほかの bit と組み合わせた RAISE、上に置くウィンドウが 0 の ABOVE（単独でも）、SHOW のない ALPHA のうち単独でないもの（MOVE と、RESET と、RESET | OUT と）、SHOW と MOVE 以外と組み合わせた ALPHA（ABOVE、RAISE と）は、要求全体をエラーにして切断する。単独の ALPHA は、管理していないウィンドウには 1（拒否）、管理すると 0〜1 なら SUBLEVEL の有無によらず 0、範囲外と NaN は 1（拒否）になり、移動と組み合わせるとクライアントがエラーにする。所有者を管理対象から外した後は、1 以外を覚えているウィンドウへの 1 だけが 0 で、ほかは 1（拒否）になる。1 以外を 512 のウィンドウに覚えさせた後は、新しいウィンドウには 1（拒否）、覚えているウィンドウへの別の値と、覚えていないウィンドウへの 1 は 0 で、1 つが消えたら新しいウィンドウにも 0 になる。ALPHA 付きの SHOW は、alpha が 0〜1 なら移動の有無によらず 0、範囲外（-0.1、1.5）と NaN は 1（拒否）になる。ALPHA で見せたウィンドウも、所有者を管理対象から外した後に RESET でき、その後は拒否される。ALPHA で見せた後に消えたウィンドウは、更新が消えたと見つけた後も、所有者を管理対象から外して RESET でき、2（未適用）になる。256 のウィンドウを ALPHA で見せた後、1 つが消えたら、新しいウィンドウを ALPHA で見せられる。テストプロセスのウィンドウを、別のウィンドウの上に出して（ABOVE）から片付ける（RESET と OUT）と、どちらも 0 になる。単独の ABOVE も 0 になる。画面に出したことのないウィンドウの RAISE は 2（未適用）、テストプロセスが自分の接続で画面に出した（order in）後は 0 になる。別のプロセス（テストのバイナリを子プロセスとして動かす）がテストプロセスを管理して、画面に出したそのウィンドウに送ると、SHOW・RAISE・RESET は 0、ABOVE（SHOW 付きも単独も）と RESET | OUT は 1（拒否）になる。transform が実際に適用されるかは、Dock でないテスト用のホストでは確かめられないので、状態だけを確かめる（適用は実際の Dock で `transform` のプローブが確かめる）。GROUP は、ウィンドウが管理対象でなければ 1（拒否）。テストプロセスを管理しても、上に置くウィンドウがテストプロセス自身のもの（ウィンドウそのものを含む）なら 1（拒否）になる。別のプロセスが自分のプロセスとテストプロセスを管理すると、自分のウィンドウをテストプロセスのウィンドウのグループに入れる GROUP は WindowServer に渡し（効くかは、テスト用のホストでは見ない）、自分の別のウィンドウや、そのウィンドウ自身のグループに入れる GROUP と、テストプロセスを管理から外した後の GROUP は 1（拒否）になる。テストプロセスのウィンドウ（管理されていても自分のものではない）を、テストプロセスの別のウィンドウのグループに入れる GROUP も 1（拒否）。上に置くウィンドウが 0 の GROUP と、SUBLEVEL・ABOVE・MOVE・RAISE と組み合わせた GROUP は切断される。SHADOW は、管理していないウィンドウの「消す」が 1（拒否）、管理すると 0 になる。消したことのないウィンドウへの「戻す」は 0（何もしない）。所有者を管理対象から外した後は、消したウィンドウへの「戻す」だけが 0 で、もう一度の「戻す」と「消す」は 1（拒否）になる。移動か sublevel と組み合わせるとクライアントがエラーにし、欄が 2 のもの、SUBLEVEL・MOVE・ALPHA と組み合わせたものはブリッジが切断する。512 のウィンドウの影を消した後は、新しいウィンドウには 1（拒否）、消したウィンドウへの「消す」は 0 で、1 つが消えたら新しいウィンドウにも 0 になる。テスト用のホストでは tags が変わらないので、状態だけを確かめる（影が消えるのは、実際の Dock で `tools/fixture/shadow_e2e.py` が確かめる）。
- クリップ（bit 7）:
  - 符号化: 項目は 112 bytes で、オフセット 68・100・104・108 に、クリップの矩形、radius、scale、anchor（RIGHT 1、BOTTOM 2）が入る。BELOW は SHOW | BELOW と上に置くウィンドウになる。クリップのない SHOW は 68 bytes の後ろがすべて 0。`Clip::Release` だけの項目も 1 つの更新になる。
  - クライアントの検査: bit 7 のないブリッジ（bit 2 がないときも）に `Fit::Shift`・`Clip::To`・`Clip::Release`・`Show::Below` を送るとエラーになる。`Fit::Shift` は矩形に見せる `Show`（At・Faded・Above・Below）とだけ、`Clip` は Reset・Away・Raise・Group・Shadow・Opacity 以外とだけ組み合わせられ、`Below { window: 0 }` はエラーになる。有限でない矩形、幅・高さが 0 以下、負か有限でない radius、1〜4 の外の scale（f32 に直した値で見る）もエラーになる。
  - payload の組み合わせ: CLIP | UNCLIP、RESET・RESET | OUT・RAISE・GROUP・SHADOW・単独の ALPHA と組み合わせた CLIP / UNCLIP、SHOW のない TRANSLATE（単独、MOVE と、ALPHA と、FILL と）、TRANSLATE のない FILL、上に置くウィンドウが 0 の BELOW、ABOVE・RESET・OUT・RAISE・GROUP・SHADOW・ALPHA のフェードと組み合わせた BELOW は、要求全体をエラーにして切断する。単独の CLIP / UNCLIP、MOVE・SUBLEVEL・SHOW・フェード・ABOVE と組み合わせたもの、SHOW | BELOW（CLIP・TRANSLATE・SUBLEVEL 付きも）、単独の BELOW、SHOW | TRANSLATE（FILL・UNCLIP 付きも）は通る。
  - payload の値: 幅・高さが 0 以下、NaN や無限大を含む矩形、1e7 を超える矩形、負か NaN の radius、0・4.5・無限大の scale、未知の anchor の bit（4）は 1（拒否）になる。UNCLIP の項目では、クリップの欄（NaN でも）を読まない。
  - 許す相手と記録: どのプロセスのものでもないウィンドウの CLIP と UNCLIP は 1（拒否）。テストプロセス自身のウィンドウは、管理しなくても CLIP でき、UNCLIP すると 0、もう一度の UNCLIP は（覚えていないので）1（拒否）になる。管理すると、TRANSLATE（左上、右下 + FILL）・BELOW・ALPHA のフェードとの組み合わせが 0 になる。管理対象から外した後の RESET は、transform とクリップを一度に戻し、その後の UNCLIP は 1（拒否）になる。同じ要求で CLIP の後に RESET を送ると、RESET が残る。
  - 記録の上限: クリップは 256 枚までで、257 枚目は 1（拒否）。1 つが消えたら、新しいウィンドウもクリップできる（ほかの記録と同じテストの中で確かめる）。
  - region の段の計算（`native/clip.h` をテスト用のホストの `--clip-rects` で呼ぶ）: radius が 0・負・NaN なら矩形そのもの（端数も残す）。1x で 24pt なら角 1 つ 24 段、上から順に隙間なく並び、どの辺も画素の境にあり、左右に同じだけ削られ、各段の削り幅は段の中央で弧が切る幅を丸めたもの（一番上は 19pt）、中央は 1 枚。2x では半 pt の段で、端数のある矩形はまず画素の境まで広げる。4x で 100pt でも 1 角 64 段まで。radius は短い辺の半分までに収める。1px より小さい矩形は 1px になる。端数の radius と負の原点でも、上下・左右の対称が保たれる。
  - テスト用のホストは Dock ではないので、クリップが実際に効くかは見ず、状態だけを確かめる（効くことは、実際の Dock で `examples/clip.rs` が確かめる）。
- 別の場所に見せられるのは 256 枚までで、257 枚目は拒否される。同じウィンドウを見せ直しても枠は増えず、RESET すると枠が空く。見せていたウィンドウを解放すると、次の SHOW が 2（未適用）になり、枠が空く。
- テストプロセスがウィンドウを解放した後は、自分の接続の問い合わせからも消えるまで待ってから、次の要求を送る。解放はメッセージで届くので、ほかの接続から見えなくなるのが遅れることがある（並列実行のときに、まれに起きた）。

テストプロセスは終了時に回収する。

## 実機検証

2026-11-14、macOS 26.2 (25C56)、Apple M5 / arm64、UID 501、SIP disabled、稼働中カーネルに `-arm64e_preview_abi` がある実機で実施した。最終 native build ID は `f5b32395fc840db3`。

| 確認 | 結果 |
|---|---|
| Rust → sudo ヘルパー → Dock → HELLO | 成功。ヘルパー exit 0、protocol 1、capabilities `0x1` |
| 稼働中に `dock inject --sudo-stdin < /dev/null` | 成功。認証入力なしで同じ PID / build を再利用 |
| `dock stop` | 成功。ソケット消失、status は ENOENT、Dock 自体は生存 |
| 同じ Dock で停止後に再注入 | 成功。constructor に依存せず listener を再起動 |
| 不正な Mach-O ファイルを直接ヘルパーに指定 | exit 1、`payload startup failed (-1)` と `dlopen` の理由を取得。Dock PID 99462 は生存し、次の正常注入も成功 |
| 解決後223 bytes の dylib パス | 成功。PoC の固定長パス制限を超えて読み込み、HELLO / STOP も成功 |
| listener 稼働中に Dock PID 99462 へ TERM | launchd が PID 5464 を起動。新 PID に同じ最終ビルドを再注入し、SkyLight CID 721939 を取得 |
| 最終後片付け | STOP 後に Dock を再起動。PID 6577 で生存、bridge socket 0、専用テストプロセス 0。検証用の不正 dylib / 長いパスのコピーを削除 |
| `cargo test` | 7 件合格、失敗・無視 0 |
| Clippy / rustfmt / clang-format | 警告・差分なし。native は `-Wall -Wextra -Werror` でビルド |

修正前の初回実機試験では、注入自体は成功したが、ヘルパーが後片付け時の `code_is_idle` で `EXC_ARM_PAC_FAIL` / SIGBUS となった。Dock は生存し、HELLO と STOP が可能だった。クラッシュログと SDK の accessor 実装から、別プロセスの PC をローカルで認証していたことを特定した。署名を除去して範囲比較する実装に変更し、回帰テストを追加した。以降の実機注入ではヘルパーは正常終了し、scratch 保持警告も発生していない。

ユーザーのウィンドウ、システム設定、既存の yabai.osax は変更していない。yabai / skhd も起動していない。ヘルパー / dylib の通常のビルドキャッシュは 0700 のユーザー専用ディレクトリに残る。今回の確認対象は注入とライフサイクルであり、本体側のウィンドウ操作・144Hz フレームループはまだ含まない。その性能の根拠は既存の [PoC 1 記録](../research/poc-results.md) に限る。

### M2（2026-11-15）

`MANAGE` / `MOVE` を加えたペイロードを、同じ Dock に `dock stop` → `dock inject --sudo-stdin` で入れ直した（3 回。最後の build は `38cdec5b9d75bead`）。

| 確認 | 結果 |
|---|---|
| `dock status` | protocol 1、capabilities `0x3`（移動に使う関数をすべて解決） |
| `tools/fixture/tile_e2e.py` | fixture のウィンドウだけが動いた。`move!`（拒否・失敗）は 0 件。詳細は [tiling.md](tiling.md) の「実機検証」 |
| `examples/move_resize.rs` | Dock 経由の移動は中央値 0.16ms 前後（transaction でも direct でも同じ） |

修正の前は、`run` の接続が 3 秒の無通信タイムアウトで切られ、次の `MOVE` が broken pipe になった。待っているだけのクライアントは切らないように変えた。

その後、`MOVE` の VERIFY を加えたペイロードを、同じ手順で入れ直した（4 回目、build `222dfd3466b16d65`）。

| 確認 | 結果 |
|---|---|
| `dock status` | protocol 1、capabilities `0x3`（読み戻しの関数を含む 13 個をすべて解決） |
| `examples/move_resize.rs`（各 20 回、240 回） | VERIFY の判定は 240 回すべて「移動」で、プローブ自身が応答の直後に別の接続から読んだ位置と、すべて一致した（transaction、DIRECT、fixture が 200ms 止まっている間を含む）。移動のみの往復の中央値は、0.308ms（VERIFY なし）から 0.424ms になった（どちらもプローブ自身の読み取りを含む） |
| `tools/fixture/tile_e2e.py`（2 回） | 2 回とも 21 項目すべて合格。`move!` は 0 件で、未適用の誤検出はなかった |

### M3（2026-11-15）

`UPDATE` と、接続が閉じたときの transform の復元を加えたペイロードを、同じ手順で入れ直した（build `861b87115323b965`）。

| 確認 | 結果 |
|---|---|
| `dock status` | protocol 1、capabilities `0x7`（`SLSTransactionSetWindowTransform` を解決） |
| `examples/transform.rs` | fixture のウィンドウ 1 枚で全項目合格。SHOW は transform だけを変え、bounds を変えない。移動と SHOW を 1 回で送ると、bounds は動き、見た目は元の矩形に残る（移動が先、transform が後）。RESET で今の位置の transform に戻る。144Hz で 115 フレームの往復は中央値 0.157ms、p95 0.260ms、最大 2.211ms。2 本目の接続から別の場所に見せて閉じると、3.6ms で元の transform に戻った |
| `tools/fixture/tile_e2e.py` | アニメーションあり・なしとも全項目合格。詳細は [animation.md](animation.md#実機検証) |

レビューの指摘への修正（2 回目の読み取りと、RESET を commit の後に直すこと）を入れたペイロードを、`dock stop` の後に入れ直した（build `2fd3eb373423f0b4`、capabilities `0x7`）。`examples/transform.rs` は 4 回とも全項目合格した。1 枚の 1 フレームの往復の中央値は、入れ直した直後の 1 回目だけ 1.648ms で、続く 3 回は 0.190〜0.199ms だった。フレームの経路（SHOW だけ、読めないウィンドウなし）で増えた処理はない。

- transform を Dock でないプロセスから設定しても、WindowServer は適用しない（`MOVE` と同じ）。`SLSGetWindowTransform` は、どの接続から読んでも、適用されている値を返した。
- transform を変えても、bounds は変わらず、ウィンドウの通知も来ない。

### 代役の出し入れ（2026-11-15）

`UPDATE` に ABOVE と OUT を加えたペイロードを、`dock stop` の後に入れ直した（build `e62b9ccd908dac07`、capabilities `0x7`）。

| 確認 | 結果 |
|---|---|
| `cargo test`（ネイティブテストを含む） | 全件合格。ABOVE と OUT の組み合わせ、上に置くウィンドウが 0 の ABOVE は拒否され、ABOVE で出したウィンドウは、RESET と OUT で片付けられる |
| 画面の取り込み（リサイズのドラッグを離す操作、24 回） | meguriwm の代役は、Dock の ABOVE で出すと、送ってから約 14ms 後に見えた。OUT で外すと、送ってから 10〜17ms 後に消えた（[animation.md](animation.md#代役)） |
| `tools/fixture/tile_e2e.py` | アニメーションあり 2 回、`--no-animations` 1 回、`--no-borders` 2 回、すべて全項目合格 |

- Dock の接続の transaction で、別のプロセス（meguriwm）のウィンドウの重ね順も変えられた。代役をブリッジだけが出し入れするのは、代役を出すときの transform と重ね順、片付けと本物の RESET を、それぞれ 1 つの transaction にするためである。

### 重ね順を変えるのは自分のウィンドウだけ（2026-11-15）

ABOVE と OUT を、接続してきたプロセスのウィンドウだけに限り、使える組み合わせを SHOW | ABOVE と RESET | OUT に絞ったペイロードを、`dock stop` の後に入れ直した（build `d395982e5b5d2250`、capabilities `0x7`）。それまでは、管理対象のアプリのウィンドウも、OUT だけで画面から外せた。

| 確認 | 結果 |
|---|---|
| `cargo test`（ネイティブテストを含む） | 全件合格。別のプロセスからの ABOVE と RESET \| OUT は 1（拒否）、SHOW と RESET は 0 |
| `tools/fixture/tile_e2e.py` | アニメーションあり、`--no-animations`、`--no-borders`、各 1 回、すべて全項目合格 |

### 持ち上げたウィンドウを前面へ（2026-11-15）

`UPDATE` に RAISE を加え、ABOVE を単独でも使えるようにしたペイロードを、`dock stop` の後に入れ直した（build `6129e5200102bbb3`、capabilities `0x7`）。

| 確認 | 結果 |
|---|---|
| `cargo test`（ネイティブテストを含む） | 全件合格。画面に出したことのないウィンドウの RAISE は 2（未適用）、テストプロセスが画面に出した後は 0。別のプロセスからの RAISE は 0、単独の ABOVE は 1（拒否）。ほかの bit と組み合わせた RAISE は切断される |
| `tools/fixture/tile_e2e.py` | `--focus`、`--focus --no-animations`、`--focus --no-borders`、既定、各 1 回、すべて全項目合格。運んでいる間、持ち上げたウィンドウは fixture のウィンドウの最前面にあった。各手順の後、ボーダーはそれぞれのウィンドウのすぐ上にあった |

- Dock の接続の transaction で、別のアプリ（fixture）のウィンドウを前面に出せた。yabai の `window --raise` も、Dock の中で `SLSOrderWindow(SLSMainConnectionID(), wid, 1, 0)` を呼ぶ。
- その後、2 回とも読めなかったウィンドウの大きさと属性を読まないように直し（読んでいない値を比べていた。結果は使っていなかった）、`dock stop` の後に入れ直した（build `cbd6842bb058b8dd`）。`cargo test` は全件合格、`tile_e2e.py` は上の 4 通りとも全項目合格。

### sublevel の実機確認（2026-11-16）

`UPDATE` に SUBLEVEL を加えたペイロードを、`dock stop` の後に入れ直した（build `a8fa83d1ab10eb31`、capabilities `0xf`）。`examples/transform.rs` と `examples/border.rs` は全項目合格した。

`examples/sublevel.rs` は、fixture を 2 つ（別々のアプリとして）起動し、1 枚ずつのウィンドウを重ねる。T をタイルの sublevel（-20）に、F を 0 のままにして、T をいろいろな方法で前面へ出す。それぞれの後、400ms の間、数 ms ごとに重ね順を読む。3 回とも全項目合格した。

| 確認 | 結果 |
|---|---|
| 管理対象でないアプリのウィンドウの SUBLEVEL | 1（拒否）。sublevel は 0 のまま |
| T を -20 に | 0。`SLSGetWindowSubLevel` で -20 と読め、F が T の前に来た |
| Dock の RAISE、`process::focus_window`（アプリが前面に出る）、AX の `AXMain` と `AXRaise`、T の F に覆われていない所のクリック（T のアプリが前面に出た） | どれの後も、すべての標本で F が T の前にあった。T は -20 のまま |
| T のアプリを管理対象から外した後 | -5 は 1（拒否）、0 に戻すのは 0。もう一度 0 にするのは 1（覚えていないため） |
| 接続を閉じた後 | T は 0 に戻り、AX の raise で F の前に出た |

- Dock の接続の transaction で、ほかのアプリのウィンドウの sublevel を変えられた。アプリが前面に出ても、アプリ自身がウィンドウを前に出しても（クリック）、sublevel は保たれた。
- -20 のウィンドウは、ほかのアプリの sublevel 0 のウィンドウすべての後ろになる。クリックの確認では、デスクトップしかない点を探して、そこへ T を動かしてから押す。
- ALPHA と合わせて、SUBLEVEL を bit 4・`UPDATE` の 128 に、項目を 68 バイトに変えた後、`dock stop` の後に入れ直した（build `ebb977a1cfd39161`、capabilities `0x1f`）。`examples/sublevel.rs` は 3 回とも全項目合格した。`tile_e2e.py` は `--focus`、`--focus --no-animations`、既定とも、残りの全項目合格。管理対象でないアプリ（kitty）のウィンドウが右下の領域に重なっていたため、タイルを押す手順と指す手順（ドラッグでの大きさ変え 3 つ、タイルを運ぶ 2 つ、ポインタの下のウィンドウ）は飛ばした（タイルはそのウィンドウの後ろになり、押すとそちらに当たる）。既定の 1 回目は、動いている間のボーダーの標本の欠けと、2 回目での配置で不合格になったが、もう一度動かすと合格した。

### ordering group の実機確認（2026-11-16）

`UPDATE` に GROUP を加えたペイロードを、`dock inject --replace` で入れ直した（build `1d95c21ae82f8459`、capabilities `0x3f`）。ボーダーで確かめたことは [border.md](border.md#クリックでボーダーが暗くなる) にある。

| 確認 | 結果 |
|---|---|
| `cargo test`（ネイティブテストを含む） | 全件合格。管理対象でないウィンドウとの GROUP は 1（拒否）、管理した後は WindowServer に渡す（テスト用のホストは Dock でないので、効くかは見ない）。別のプロセスのウィンドウの GROUP は 1（拒否）。上に置くウィンドウが 0 の GROUP と、SUBLEVEL・ABOVE・MOVE・RAISE と組み合わせた GROUP は切断される |
| `SLSCopyAssociatedWindows` | 入れた後、各ウィンドウのグループは「ボーダーとウィンドウ」になった。同じボーダーを入れ直しても（ブリッジにつなぎ直した後）、中身は変わらなかった。`dock stop` の後も、Dock が動いている間は残った |
| クリック | WindowServer は、クリックしたウィンドウと一緒にボーダーを前へ出し、ボーダーはウィンドウの直上から動かなかった |

2026-11-17、上に置くウィンドウを、クライアントとは別のプロセスのものに限った（上の `UPDATE` を参照）。このペイロードは、実機の Dock にはまだ入れていない（入れ直しには sudo が要る）。`cargo test` のネイティブテストで、拒否される組み合わせと、別のプロセスのウィンドウとの GROUP が WindowServer に渡ることを確かめた。

### クリップの実機確認（2026-11-22）

`UPDATE` に CLIP・UNCLIP・TRANSLATE・FILL・BELOW（bit 7）を加えたペイロードを `dock inject --replace` で入れ直し（build `d0807439554170fd`、capabilities `0xff`）、仮想ディスプレイ上で `examples/clip.rs`（[non-stretch-resize.md](../design/non-stretch-resize.md) §4.1 の 10 項目）を 1x・2x HiDPI・`--sigterm-dock` で実行し、全項目合格した。

```sh
cargo run --example clip -- <MeguriFixture binary> [--sigterm-dock] [--no-click] [--only 1,2,...]
```

| 確認 | 結果 |
|---|---|
| `cargo test --workspace` / `cargo clippy --workspace --all-targets` | 全件合格（`meguri-dock` 25 件合格）、警告なし |
| 項目 1・2（Shift 左上・右下アンカー、FILL 4 通り） | すべて期待 transform と一致、bounds 不変 |
| 項目 3（クリップ固定で平行移動） | クリップ矩形 `860,464 200x152` に留まり、内側の一致率 1.000、2 枚間で中身が移動（994 画素差） |
| 項目 4（平行移動＋クリップ中の `SLSHWCaptureWindowList`） | 3 パターン（クリップ外へ大きくずらした場合を含む）とも自分の大きさ `300x232 px` 全体を撮影（透明率 0.0025、元画像との一致率 1.000） |
| 項目 5（RESET でクリップ解除・影復帰） | クリップ中は全辺の影 0.000、RESET で 1pt 縁を含む全体と影（下辺 0.161）が元どおりに復帰 |
| 項目 6（20 回連続 CLIP / `NULL` 解除） | 全 20 回 Moved、Dock PID 不変・生存 |
| 項目 7（2 本目接続の切断・Dock への `SIGTERM`） | 接続切断後 108ms 以内に解除・影復帰。Dock に SIGTERM 後 0.1s で新 Dock 起動、WindowServer がクリップ override を自動解除しクリップ外の hit test が fixture に復帰 |
| 項目 8（BELOW 重ね順） | 他プロセスは Refused、自プロセス背景板は fixture 直下に入り 1:1 表示、AWAY で消去 |
| 項目 9（角丸 region、radius 24pt） | 1x で 4 隅 `[7, 7, 7, 7] px`（理論値 7.03px）、2x HiDPI で 4 隅 `[14, 14, 14, 14] px`（理論値 14.06px）、radius 0 で `[0, 0, 0, 0]` |
| 項目 10（クリップ外の実クリック貫通） | hit test・`CGEventPost` の実クリックとも背後の fixture に到達し、背後のアプリ・ウィンドウが前面へ移動 |
