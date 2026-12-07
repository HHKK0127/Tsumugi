/** @jsxImportSource @opentui/solid */
import { createSignal, For, Show, type Accessor } from "solid-js"
import { spawnSync } from "node:child_process"
import * as fs from "node:fs"
import * as os from "node:os"
import * as path from "node:path"

// tsumugi-sidebar — tsumugi の `list` を TUI サイドバー（sidebar.content）に表示する。
//
// データ源は CLI のみ（MCP は叩かない）:
//   tsumugi --root <ROOT> list --format json --with-source-ref --max-title 60
// 2回目以降は前回の etag を `--etag` で渡し、{"unchanged":true} なら再描画しない。
//
// クリックで選択トグル、長押し（500ms 以上）で完了:
//   □ / ▪ クリック → show で version を読み、start_task --expected-version（選択）
//   ■ クリック     → show で version を読み、unarchive_task --expected-version（解除）
//   長押し         → show で version を読み、complete_task --expected-version（完了）
//   VERSION_CONFLICT → 3秒表示 + etag 破棄して即再取得
//   NOT_READY        → details.why の先頭コードを3秒表示（force はしない）
//   押下中は ▣、実行中の行は淡色、同一行の 400ms 以内の再クリックは無視。
//
// V2 TUI プラグイン規約（plugin-sidebar と同一）:
//   export default { id, setup(context) }  +  context.ui.slot({ append, render })
// BIN / ROOT / DB は環境変数で上書きできる（既定は一般的なパス）。
//   TSUMUGI_BIN  — the tsumugi CLI binary
//   TSUMUGI_ROOT — the project whose tasks are shown
//   TSUMUGI_DB   — the database (default: $XDG_DATA_HOME/tsumugi/todo.db)

const BIN = process.env.TSUMUGI_BIN ?? "/usr/local/bin/tsumugi"
const ROOT = process.env.TSUMUGI_ROOT ?? process.cwd()
const DB =
  process.env.TSUMUGI_DB && process.env.TSUMUGI_DB.trim()
    ? process.env.TSUMUGI_DB
    : path.join(
        process.env.XDG_DATA_HOME && process.env.XDG_DATA_HOME.trim()
          ? process.env.XDG_DATA_HOME
          : path.join(os.homedir(), ".local", "share"),
        "tsumugi",
        "todo.db",
      )
const OK_POLL_MS = 5_000
const ERROR_POLL_MS = 15_000
const MAX_TITLE = 60
const TIMEOUT_MS = 10_000
const NOTICE_MS = 3_000
const DOUBLE_CLICK_MS = 400
// Held at least this long = a long press (archive). Shorter = a short press
// (start / complete). Measured from `onMouseDown` to `onMouseUp`.
const LONG_PRESS_MS = 500

type Row = {
  id: string
  // The server's display form (`#018`). `id` is the bare input form.
  display_id?: string | null
  title: string
  status: string
  blocked: boolean
  version: number
  source_ref?: string | null
}

type Doc = {
  tasks: Row[]
  error?: string
}

type Notice = {
  text: string
  variant: "info" | "success" | "warning" | "error"
}

type Options = {
  pollMs?: number
}

type FetchResult =
  | { kind: "unchanged" }
  | { kind: "ok"; tasks: Row[]; etag?: string }
  | { kind: "error"; message: string }

type Shown = { version: number; status: string }

type CliResult = {
  status: number
  stdout: string
  stderr: string
  error?: string
}

type ActionResult =
  | { kind: "ok"; version: number; status: string }
  | { kind: "refused"; code: string; message: string; why?: string }
  | { kind: "error"; message: string }

function mark(message: string) {
  try {
    const target = path.join(os.tmpdir(), "opencode", "plugin_tsumugi_sidebar.log")
    fs.mkdirSync(path.dirname(target), { recursive: true })
    fs.appendFileSync(target, new Date().toISOString() + " " + message + "\n")
  } catch {
    // マーカー失敗でプラグインを壊さない
  }
}

function shortError(error: unknown): string {
  const text = error instanceof Error ? error.message : String(error)
  return text.replace(/\s+/g, " ").trim().slice(0, 90)
}

function spawnCli(args: string[]): CliResult {
  let result: ReturnType<typeof spawnSync>
  try {
    result = spawnSync(BIN, args, {
      encoding: "utf8",
      timeout: TIMEOUT_MS,
      env: { ...process.env, TSUMUGI_DB: DB },
      maxBuffer: 8 * 1024 * 1024,
    })
  } catch (error) {
    return { status: -1, stdout: "", stderr: "", error: shortError(error) }
  }
  const stdout = (result.stdout ?? "").toString()
  const stderr = (result.stderr ?? "").toString()
  if (result.error) {
    const code = (result.error as any).code
    const message =
      code === "ENOENT" ? `tsumugi が見つかりません: ${BIN}` : shortError(result.error)
    return { status: -1, stdout, stderr, error: message }
  }
  return { status: result.status ?? -1, stdout, stderr }
}

function asRow(raw: any): Row | undefined {
  if (!raw || typeof raw !== "object") return undefined
  if (typeof raw.id !== "string" || typeof raw.title !== "string") return undefined
  return {
    id: raw.id,
    display_id: typeof raw.display_id === "string" ? raw.display_id : null,
    title: raw.title,
    status: typeof raw.status === "string" ? raw.status : "todo",
    blocked: raw.blocked === true,
    version: typeof raw.version === "number" ? raw.version : 0,
    source_ref: typeof raw.source_ref === "string" ? raw.source_ref : null,
  }
}

function fetchList(etag?: string): FetchResult {
  const args = [
    "--root",
    ROOT,
    "list",
    "--format",
    "json",
    "--with-source-ref",
    "--max-title",
    String(MAX_TITLE),
  ]
  if (etag) args.push("--etag", etag)

  const result = spawnCli(args)
  if (result.error) return { kind: "error", message: result.error }
  if (result.status !== 0) {
    const stderr = result.stderr.trim().split("\n").filter(Boolean).pop()
    const stdout = result.stdout.trim().split("\n").filter(Boolean).pop()
    return {
      kind: "error",
      message: shortError(stderr || stdout || `終了コード ${result.status}`),
    }
  }

  const text = result.stdout.trim()
  if (!text) return { kind: "error", message: "tsumugi list が空を返しました" }

  let parsed: any
  try {
    parsed = JSON.parse(text)
  } catch (error) {
    return { kind: "error", message: "JSON を解析できません: " + shortError(error) }
  }

  if (parsed && parsed.unchanged === true) return { kind: "unchanged" }
  if (!parsed || !Array.isArray(parsed.tasks)) {
    return { kind: "error", message: "list の JSON に tasks がありません" }
  }

  const tasks: Row[] = []
  for (const item of parsed.tasks) {
    const row = asRow(item)
    if (row) tasks.push(row)
  }
  return {
    kind: "ok",
    tasks,
    etag: typeof parsed.etag === "string" ? parsed.etag : undefined,
  }
}

/** The freshest version just before a write (the optimistic-lock pre-step). */
function fetchShow(id: string): { kind: "ok"; shown: Shown } | { kind: "error"; message: string } {
  const result = spawnCli(["--root", ROOT, "show", id])
  if (result.error) return { kind: "error", message: result.error }
  if (result.status !== 0) {
    const line = result.stderr.trim().split("\n").filter(Boolean).pop()
    return { kind: "error", message: shortError(line || `終了コード ${result.status}`) }
  }
  let parsed: any
  try {
    parsed = JSON.parse(result.stdout.trim())
  } catch (error) {
    return { kind: "error", message: "show の JSON を解析できません: " + shortError(error) }
  }
  if (typeof parsed.version !== "number" || typeof parsed.status !== "string") {
    return { kind: "error", message: "show の JSON に version/status がありません" }
  }
  return { kind: "ok", shown: { version: parsed.version, status: parsed.status } }
}

function runAction(
  verb: "start_task" | "complete_task" | "unarchive_task",
  id: string,
  version: number,
): ActionResult {
  const result = spawnCli([
    "--root",
    ROOT,
    verb,
    id,
    "--expected-version",
    String(version),
    "--json",
  ])
  if (result.error) return { kind: "error", message: result.error }

  let parsed: any
  try {
    parsed = JSON.parse(result.stdout.trim() || "{}")
  } catch (error) {
    return { kind: "error", message: `${verb} の JSON を解析できません: ` + shortError(error) }
  }

  if (result.status === 0) {
    return {
      kind: "ok",
      version: typeof parsed.version === "number" ? parsed.version : version + 1,
      status: typeof parsed.status === "string" ? parsed.status : "",
    }
  }

  const failure = parsed?.error
  if (failure && typeof failure.code === "string") {
    const why = Array.isArray(failure.details?.why) ? failure.details.why[0]?.code : undefined
    return {
      kind: "refused",
      code: failure.code,
      message:
        typeof failure.message === "string" ? failure.message : `${verb} が拒否されました`,
      why: typeof why === "string" ? why : undefined,
    }
  }
  const line =
    result.stderr.trim().split("\n").filter(Boolean).pop() ||
    result.stdout.trim().split("\n").filter(Boolean).pop()
  return { kind: "error", message: shortError(line || `終了コード ${result.status}`) }
}

// The server owns the display form; the sidebar only draws it. The fallback
// keeps an older server (no `display_id`) readable without re-padding here.
function label(row: Row): string {
  return row.display_id ?? `#${row.id}`
}

function marker(row: Row): string {
  if (row.status === "in_progress") return "■"
  if (row.blocked) return "▪"
  return "□"
}

function View(props: {
  theme: any
  doc: Accessor<Doc>
  busyId: Accessor<string | undefined>
  pressedId: Accessor<string | undefined>
  notice: Accessor<Notice | undefined>
  onPress: (row: Row) => void
  onRelease: (row: Row) => void
  onLeave: (row: Row) => void
  onHover: (row: Row) => void
}) {
  const text = () => props.theme?.text ?? {}
  const feedback = () => props.theme?.feedback ?? {}
  const blockedCount = () => props.doc().tasks.filter((task) => task.blocked).length
  // While the button is held the row shows `▣`, so a long press is visible.
  const rowMarker = (row: Row) => (props.pressedId() === row.id ? "▣" : marker(row))
  const markerColor = (row: Row) => {
    if (props.pressedId() === row.id) return feedback()?.warning?.base ?? text().base
    if (row.status === "in_progress") return feedback()?.success?.base ?? text().muted
    if (row.blocked) return feedback()?.warning?.base ?? feedback()?.error?.base ?? text().muted
    return text().muted
  }
  const noticeColor = (notice: Notice) => {
    if (notice.variant === "error") return feedback()?.error?.base ?? text().muted
    if (notice.variant === "success") return feedback()?.success?.base ?? text().muted
    if (notice.variant === "warning") return feedback()?.warning?.base ?? text().muted
    return text().muted
  }
  return (
    <box>
      <text wrapMode="none">
        <span style={{ bold: true, fg: text().base }}>{"tsumugi"}</span>
        <span style={{ fg: text().faint }}>
          {() => `  open ${props.doc().tasks.length} / blocked ${blockedCount()}`}
        </span>
      </text>
      <text wrapMode="none" fg={text().faint}>
        {"────────────────"}
      </text>
      <Show when={props.notice()}>
        {(notice) => (
          <text wrapMode="none">
            <span style={{ fg: noticeColor(notice()) }}>{() => `• ${notice().text}`}</span>
          </text>
        )}
      </Show>
      <Show when={props.doc().error}>
        {(error) => (
          <text wrapMode="none">
            <span style={{ fg: feedback()?.error?.base ?? text().muted }}>{() => `⚠ ${error()}`}</span>
          </text>
        )}
      </Show>
      <For each={props.doc().tasks}>
        {(row) => (
          // The mouse handlers go on the row BOX, not the text: OpenCode's
          // built-in sidebar rows do the same, and a `<text>` does not receive
          // the click. `width=100%`/`height=1` give the row a hit area.
          <box
            flexDirection="row"
            width="100%"
            height={1}
            flexShrink={0}
            onMouseOver={() => props.onHover(row)}
            onMouseOut={() => props.onLeave(row)}
            onMouseDown={() => props.onPress(row)}
            onMouseUp={(event: any) => {
              if (event?.button !== 0) return
              event?.stopPropagation?.()
              props.onRelease(row)
            }}
          >
            <text wrapMode="none" selectable={false}>
              <span style={{ fg: markerColor(row) }}>{rowMarker(row) + " "}</span>
              <span style={{ fg: text().faint }}>
                {`${label(row)}${row.source_ref ? ` (${row.source_ref})` : ""}`}
              </span>
              <span style={{ fg: props.busyId() === row.id ? text().faint : text().muted }}>
                {` ${row.title}`}
              </span>
            </text>
          </box>
        )}
      </For>
    </box>
  )
}

export default {
  id: "local.tsumugi-sidebar",
  async setup(context: any) {
    const config = (context.options ?? {}) as Options
    const okPollMs = Math.max(2_000, config.pollMs ?? OK_POLL_MS)
    const [doc, setDoc] = createSignal<Doc>({ tasks: [] })
    const [busyId, setBusyId] = createSignal<string | undefined>()
    const [pressedId, setPressedId] = createSignal<string | undefined>()
    const [notice, setNotice] = createSignal<Notice | undefined>()

    let stopped = false
    let running = false
    let etag: string | undefined
    let timer: ReturnType<typeof setTimeout> | undefined
    let noticeTimer: ReturnType<typeof setTimeout> | undefined
    let registered = false
    let lastLog = ""
    // Bumped by a write so an in-flight poll does not hide it behind its etag.
    let generation = 0
    let lastClick = { id: "", at: 0 }
    // Diagnostic: log the first hover per id, so a click test can tell "the
    // slot receives no mouse events" from "only onMouseUp is not delivered".
    let lastHover = ""
    // Short/long press: `onMouseDown` records the time, `onMouseUp` measures it.
    // `consumed` guards against a renderer that also emits a click event.
    let pressed: { id: string; at: number } | undefined
    let consumed = false

    const onHover = (row: Row) => {
      if (lastHover === row.id) return
      lastHover = row.id
      mark(`hover ${row.id}`)
    }

    const onPress = (row: Row) => {
      if (busyId() !== undefined) return
      pressed = { id: row.id, at: Date.now() }
      consumed = false
      setPressedId(row.id)
    }

    const onLeave = (row: Row) => {
      if (pressed?.id !== row.id) return
      pressed = undefined
      setPressedId(undefined)
    }

    const onRelease = (row: Row) => {
      const press = pressed
      pressed = undefined
      setPressedId(undefined)
      if (!press || press.id !== row.id || consumed) return
      consumed = true
      if (Date.now() - press.at >= LONG_PRESS_MS) {
        void runComplete(row)
      } else {
        void runShort(row)
      }
    }

    const render = () => (
      <View
        theme={context.theme}
        doc={doc}
        busyId={busyId}
        pressedId={pressedId}
        notice={notice}
        onPress={onPress}
        onRelease={onRelease}
        onLeave={onLeave}
        onHover={onHover}
      />
    )

    const schedule = (ms: number) => {
      if (stopped) return
      if (timer !== undefined) clearTimeout(timer)
      timer = setTimeout(() => void tick(), ms)
    }

    const announce = (text: string, variant: Notice["variant"]) => {
      setNotice({ text, variant })
      if (noticeTimer !== undefined) clearTimeout(noticeTimer)
      noticeTimer = setTimeout(() => {
        noticeTimer = undefined
        setNotice(undefined)
      }, NOTICE_MS)
    }

    const refreshNow = () => {
      etag = undefined
      generation += 1
      if (!running) schedule(0)
    }

    // Short press toggles selection: `□` selects (start), `■` deselects
    // (unstart). The version is read fresh so the optimistic lock is exact.
    const runShort = async (row: Row) => {
      const now = Date.now()
      if (busyId() !== undefined) return
      if (lastClick.id === row.id && now - lastClick.at < DOUBLE_CLICK_MS) return
      lastClick = { id: row.id, at: now }
      const shown = fetchShow(row.id)
      if (shown.kind === "error") {
        announce(shown.message, "error")
        mark(`click ${row.id} show-error ${shown.message}`)
        return
      }
      const verb = shown.shown.status === "in_progress" ? "unarchive_task" : "start_task"
      await perform(row, verb, "short", shown.shown.version)
    }

    // Long press: complete.
    const runComplete = async (row: Row) => {
      if (busyId() !== undefined) return
      const shown = fetchShow(row.id)
      if (shown.kind === "error") {
        announce(shown.message, "error")
        mark(`click ${row.id} show-error ${shown.message}`)
        return
      }
      await perform(row, "complete_task", "long", shown.shown.version)
    }

    // The shared action: read the version, run the verb, then surface the
    // result. `kind` is `short` or `long` (the log records which).
    const perform = async (
      row: Row,
      verb: "start_task" | "complete_task" | "unarchive_task",
      kind: "short" | "long",
      version: number,
    ) => {
      setBusyId(row.id)
      const verbLabel =
        verb === "start_task" ? "start" : verb === "complete_task" ? "complete" : "deselect"
      try {
        const result = runAction(verb, row.id, version)
        if (result.kind === "ok") {
          announce(
            verb === "start_task"
              ? `#${row.id} を選択しました`
              : verb === "unarchive_task"
                ? `#${row.id} の選択を解除しました`
                : `#${row.id} を完了しました`,
            "success",
          )
          mark(`click ${row.id} ${verbLabel} ${kind} ok v${version} -> v${result.version}`)
          refreshNow()
        } else if (result.kind === "refused") {
          if (result.code === "VERSION_CONFLICT") {
            announce("更新が競合しました", "warning")
            mark(`click ${row.id} ${verbLabel} ${kind} conflict v${version}`)
            refreshNow()
          } else if (result.code === "NOT_READY") {
            announce(result.why ?? "NOT_READY", "warning")
            mark(`click ${row.id} ${verbLabel} ${kind} not-ready ${result.why ?? "?"}`)
          } else {
            announce(`${result.code}: ${result.message}`, "warning")
            mark(`click ${row.id} ${verbLabel} ${kind} refused ${result.code}`)
          }
        } else {
          announce(result.message, "error")
          mark(`click ${row.id} ${verbLabel} ${kind} error ${result.message}`)
        }
      } finally {
        setBusyId(undefined)
      }
    }

    const tick = async () => {
      if (stopped || running) return
      running = true
      const startGen = generation
      let nextMs = okPollMs
      try {
        const result = fetchList(etag)
        if (stopped) return
        if (result.kind === "unchanged") {
          if (lastLog !== "unchanged") {
            mark(`unchanged etag=${etag ?? "(none)"}`)
            lastLog = "unchanged"
          }
          setDoc((previous) => (previous.error ? { tasks: previous.tasks } : previous))
        } else if (result.kind === "ok") {
          etag = result.etag
          setDoc({ tasks: result.tasks })
          mark(`ok n=${result.tasks.length} etag=${etag ?? "(none)"}`)
          lastLog = "ok"
        } else {
          nextMs = ERROR_POLL_MS
          setDoc((previous) => ({ tasks: previous.tasks, error: result.message }))
          if (lastLog !== `error:${result.message}`) {
            mark(`error ${result.message} (retry ${nextMs}ms)`)
            lastLog = `error:${result.message}`
          }
        }
      } catch (error) {
        // tick 内の想定外も落とさない
        nextMs = ERROR_POLL_MS
        setDoc((previous) => ({ tasks: previous.tasks, error: shortError(error) }))
        mark(`error(uncaught) ${shortError(error)}`)
      } finally {
        running = false
        schedule(generation !== startGen ? 0 : nextMs)
      }
    }

    try {
      context.ui.slot({ append: "sidebar.content", render })
      registered = true

      context.keymap.layer(() => ({
        mode: "global",
        commands: [
          {
            id: "local.tsumugi-sidebar.refresh",
            title: "tsumugi: refresh",
            description: "tsumugi list を再取得してサイドバーを更新",
            slash: { name: "tsumugi-refresh" },
            palette: true,
            run: () => {
              refreshNow()
              context.ui.toast.show({
                message: `tsumugi: open ${doc().tasks.length} / blocked ${doc().tasks.filter((t) => t.blocked).length}`,
                variant: doc().error ? "warning" : "info",
              })
            },
          },
        ],
      }))

      mark(`setup bin=${BIN} root=${ROOT} poll=${okPollMs}ms`)
      await tick()
    } catch (error) {
      const message = shortError(error)
      mark(`setup failed: ${message}`)
      setDoc({ tasks: [], error: `tsumugi sidebar の初期化に失敗: ${message}` })
      if (!registered) {
        try {
          context?.ui?.slot?.({ append: "sidebar.content", render })
        } catch (slotError) {
          mark(`slot fallback failed: ${shortError(slotError)}`)
        }
      }
    }

    return () => {
      stopped = true
      if (timer !== undefined) clearTimeout(timer)
      if (noticeTimer !== undefined) clearTimeout(noticeTimer)
    }
  },
}
