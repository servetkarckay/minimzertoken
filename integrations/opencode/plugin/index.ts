/**
 * MinimizerToken for OpenCode 2.x.
 *
 * The Rust binary (`minimzertoken hook`) owns all mechanism logic: environment-fact
 * micro-skills, the per-repository loop guard, envelope learning and session folding.
 * This plugin only translates OpenCode's hooks and events into the dispatcher's JSON
 * protocol and applies its answers:
 *
 *   session.hook("prompt")       -> UserPromptSubmit  opens a prompt-turn
 *   session.hook("context")      -> appends learned environment facts to the system context
 *   tool.hook("execute.after")   -> PostToolUse  folds the call; a redirect is appended to
 *                                   the tool result, a stuck notice goes to stderr
 *   session.execution.* / idle   -> Stop  closes the turn and feeds the repository envelope
 *   session.deleted / exit       -> SessionEnd  exports the session and folds it into facts
 *
 * Every hook fails open: a missing, slow or broken binary answers "no change".
 */
import { spawn, spawnSync } from "node:child_process"
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs"
import { homedir } from "node:os"
import { dirname, join, resolve } from "node:path"

const HOOK_TIMEOUT_MS = 60_000

const truthy = (v: string | undefined) =>
  ["1", "true", "yes", "on"].includes((v ?? "").trim().toLowerCase())
const disabled = () => truthy(process.env.MINIMIZERTOKEN_DISABLE) || truthy(process.env.TE_DISABLE)

const binary = () =>
  process.env.MINIMIZERTOKEN_BIN?.trim() ||
  join(homedir(), ".config", "opencode", "bin", "minimzertoken")

const stateRoot = () =>
  resolve(process.env.MINIMIZERTOKEN_HOME || join(homedir(), ".minimizertoken"))

const mode = () => (process.argv.includes("run") ? "run" : "tui")

const childEnv = () => ({ ...process.env })

function hook(payload: Record<string, unknown>): Promise<any> {
  if (disabled()) return Promise.resolve({})
  return new Promise((done) => {
    let out = ""
    let child: ReturnType<typeof spawn>
    try {
      child = spawn(binary(), ["hook", "--host", "opencode"], {
        env: childEnv(),
        windowsHide: true,
        stdio: ["pipe", "pipe", "ignore"],
      })
    } catch {
      done({})
      return
    }
    let settled = false
    const finish = (value: any) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      done(value)
    }
    const timer = setTimeout(() => {
      try {
        child.kill("SIGKILL")
      } catch {
        /* ignore */
      }
      finish({})
    }, HOOK_TIMEOUT_MS)
    ;(timer as unknown as { unref?: () => void }).unref?.()
    child.stdout?.setEncoding("utf8")
    child.stdout?.on("data", (d: string) => (out += d))
    child.on("error", () => finish({}))
    child.on("close", () => {
      try {
        const lines = out.trim().split("\n")
        finish(JSON.parse(lines[lines.length - 1] || "{}") ?? {})
      } catch {
        finish({})
      }
    })
    child.stdin?.on("error", () => {})
    try {
      child.stdin?.end(JSON.stringify(payload))
    } catch {
      finish({})
    }
  })
}

function hookSync(payload: Record<string, unknown>) {
  if (disabled()) return
  try {
    spawnSync(binary(), ["hook", "--host", "opencode"], {
      env: childEnv(),
      windowsHide: true,
      input: JSON.stringify(payload),
      timeout: HOOK_TIMEOUT_MS,
      stdio: ["pipe", "ignore", "ignore"],
    })
  } catch {
    /* fail open */
  }
}

const textOf = (content: any): string => {
  if (typeof content === "string") return content
  if (Array.isArray(content)) {
    return content
      .map((c: any) => (typeof c === "string" ? c : c?.text ?? ""))
      .filter(Boolean)
      .join("\n")
  }
  if (content && typeof content === "object" && typeof content.text === "string") {
    return content.text
  }
  return ""
}

function deliverNudge(e: any, ok: boolean, result: any, nudge: string): boolean {
  if (ok && result && typeof result === "object") {
    if (typeof result.content === "string") {
      result.content = `${result.content}\n\n${nudge}`
      return true
    }
    if (Array.isArray(result.content)) {
      result.content = [...result.content, { type: "text", text: nudge }]
      return true
    }
    if (result.content === undefined && typeof result.output === "string") {
      result.output = `${result.output}\n\n${nudge}`
      return true
    }
    if (result.content === undefined) {
      result.content = nudge
      return true
    }
    return false
  }
  if (!ok && e && typeof e === "object") {
    if (e.error && typeof e.error === "object" && typeof e.error.message === "string") {
      try {
        e.error.message = e.error.message ? `${e.error.message}\n\n${nudge}` : nudge
        if (e.error.message.includes(nudge)) return true
      } catch {
        /* read-only */
      }
    }
    if (typeof e.error === "string") {
      try {
        e.error = e.error ? `${e.error}\n\n${nudge}` : nudge
        if (e.error.includes(nudge)) return true
      } catch {
        /* read-only */
      }
    }
  }
  return false
}

const QUIET_MS = (() => {
  const raw = Number(process.env.MINIMIZERTOKEN_QUIET_MS)
  return Number.isFinite(raw) && raw > 0 ? Math.max(raw, 10_000) : 600_000
})()

async function setup(ctx: any) {
  const directory: string = ctx.location?.directory ?? ctx.location?.path ?? process.cwd()
  const open = new Set<string>()
  const unsettled = new Set<string>()
  const manuals = new Map<string, string>()
  const prompts = new Map<string, number>()
  const turns = new Map<string, string>()
  const records = new Map<string, any[]>()
  const steps = new Map<string, { sessionID: string; msg: any }>()
  const names = new Map<string, { sessionID: string; name: string }>()
  const pendingNudges = new Map<string, string>()
  const quiet = new Map<string, ReturnType<typeof setTimeout>>()

  const base = (sessionID: string, transcript = "") => ({
    session_id: sessionID,
    cwd: directory,
    transcript_path: transcript,
  })

  const notify = (text: unknown) => {
    if (typeof text === "string" && text) console.error(text)
  }

  const exportFile = (sessionID: string) =>
    join(stateRoot(), "opencode-sessions", `${sessionID}.json`)

  const loadExport = (sessionID: string): any[] => {
    const file = exportFile(sessionID)
    if (!existsSync(file)) return []
    try {
      const doc = JSON.parse(readFileSync(file, "utf8"))
      return Array.isArray(doc?.messages) ? doc.messages : []
    } catch {
      return []
    }
  }

  const writeExport = (sessionID: string): string => {
    const file = exportFile(sessionID)
    const messages = records.get(sessionID) ?? []
    if (!messages.length && existsSync(file)) return file
    try {
      mkdirSync(dirname(file), { recursive: true, mode: 0o700 })
      writeFileSync(
        file,
        JSON.stringify({ info: { id: sessionID, directory }, messages }),
        { mode: 0o600 },
      )
      return file
    } catch {
      return ""
    }
  }

  const settled = (id: string) => {
    const timer = quiet.get(id)
    if (timer) clearTimeout(timer)
    quiet.delete(id)
  }

  const cleanup = (id: string) => {
    settled(id)
    unsettled.delete(id)
    manuals.delete(id)
    prompts.delete(id)
    turns.delete(id)
    records.delete(id)
    pendingNudges.delete(id)
    for (const [mid, entry] of steps) {
      if (entry.sessionID === id) steps.delete(mid)
    }
    for (const [cid, entry] of names) {
      if (entry.sessionID === id) names.delete(cid)
    }
  }

  const start = async (id: string) => {
    if (!id || open.has(id)) return
    open.add(id)
    records.set(id, loadExport(id))
    prompts.set(id, 0)
    const out = await hook({ ...base(id), hook_event_name: "SessionStart", source: "startup" })
    const manual = out?.hookSpecificOutput?.additionalContext
    if (typeof manual === "string" && manual) manuals.set(id, manual)
    notify(out?.systemMessage)
  }

  const end = async (id: string, reason: string, stoppedNormally = true) => {
    settled(id)
    if (!open.delete(id)) return
    const file = writeExport(id)
    cleanup(id)
    await hook({
      ...base(id, file),
      hook_event_name: "SessionEnd",
      reason,
      stopped_normally: stoppedNormally,
    })
  }

  const bumpQuiet = (id: string) => {
    if (!open.has(id)) return
    settled(id)
    const timer = setTimeout(() => {
      quiet.delete(id)
      if (unsettled.has(id)) bumpQuiet(id)
      else if (open.has(id)) void end(id, "idle", true)
    }, QUIET_MS)
    ;(timer as unknown as { unref?: () => void }).unref?.()
    quiet.set(id, timer)
  }

  const closeTurn = async (id: string, succeeded: boolean) => {
    if (!id || !unsettled.delete(id)) return
    pendingNudges.delete(id)
    const file = writeExport(id)
    await hook({
      ...base(id, file),
      hook_event_name: "Stop",
      prompt_id: turns.get(id) ?? "",
      stopped_normally: succeeded,
    })
    if (mode() === "run") await end(id, "run", succeeded)
    else bumpQuiet(id)
  }

  const onExit = () => {
    for (const id of open) {
      const file = writeExport(id)
      cleanup(id)
      hookSync({
        ...base(id, file),
        hook_event_name: "SessionEnd",
        reason: "exit",
        stopped_normally: true,
      })
    }
    open.clear()
  }
  process.once("exit", onExit)

  const assistant = (sessionID: string, messageID: string) => {
    const key = messageID || "assistant"
    const existing = steps.get(key)
    if (existing && existing.sessionID === sessionID) return existing.msg
    let msg = records
      .get(sessionID)
      ?.find((m: any) => m?.info?.id === key && m?.info?.role === "assistant")
    if (!msg) {
      msg = {
        info: { id: key, role: "assistant", path: { cwd: directory } },
        parts: [],
      }
      records.get(sessionID)?.push(msg)
    }
    steps.set(key, { sessionID, msg })
    return msg
  }

  const toolPart = (msg: any, callID: string) => {
    if (!msg || !Array.isArray(msg.parts)) return undefined
    let part = msg.parts.find((p: any) => p.callID === callID)
    if (!part) {
      part = { type: "tool", callID, tool: names.get(callID)?.name ?? "", state: { status: "running", input: {} } }
      msg.parts.push(part)
    }
    return part
  }

  try {
    await ctx.session.hook("prompt", async (e: any) => {
      const id: string = e.sessionID
      if (!id) return
      await start(id)
      pendingNudges.delete(id)
      const n = (prompts.get(id) ?? 0) + 1
      prompts.set(id, n)
      const turn = `${id}:${n}`
      turns.set(id, turn)
      unsettled.add(id)
      bumpQuiet(id)
      const text: string = e.prompt?.text ?? ""
      records.get(id)?.push({
        info: { id: String(e.messageID ?? turn), role: "user" },
        parts: [{ type: "text", text }],
      })
      const out = await hook({
        ...base(id),
        hook_event_name: "UserPromptSubmit",
        prompt_id: turn,
        prompt: text,
      })
      const extra = out?.hookSpecificOutput?.additionalContext
      if (typeof extra === "string" && extra) {
        const existing = manuals.get(id)
        if (existing) manuals.set(id, `${existing}\n\n${extra}`)
        else manuals.set(id, extra)
      }
      notify(out?.systemMessage)
    })
  } catch {
    /* hook not available on this OpenCode release */
  }

  try {
    await ctx.session.hook("context", (e: any) => {
      const id: string = e.sessionID
      const manual = manuals.get(id)
      if (manual && Array.isArray(e.system)) e.system.push({ type: "text", text: manual })
    })
  } catch {
    /* hook not available on this OpenCode release */
  }

  try {
    await ctx.tool.hook("execute.after", async (e: any) => {
      const id: string = e.sessionID
      if (!id) return
      bumpQuiet(id)
      const turnAtCall = turns.get(id) ?? ""
      const ok = e.status === "completed"
      const result = ok ? e.result : undefined
      const text = ok
        ? textOf(result?.content) || String(result?.output ?? "")
        : String(e.error?.message ?? e.error ?? "")
      const meta = result?.metadata ?? e.metadata ?? {}
      const exit = typeof meta?.exit === "number" ? meta.exit : undefined
      const out = await hook({
        ...base(id),
        hook_event_name: "PostToolUse",
        prompt_id: turnAtCall,
        tool_name: e.tool,
        tool_use_id: e.id,
        tool_input: e.input ?? {},
        tool_response: {
          content: text,
          isError: !ok || (exit !== undefined && exit !== 0),
          exit_code: exit,
        },
      })
      const held = pendingNudges.get(id)
      const nudge = out?.hookSpecificOutput?.additionalContext
      const combined = [held, nudge]
        .filter((v): v is string => typeof v === "string" && Boolean(v))
        .join("\n\n")
      if (combined) {
        if (deliverNudge(e, ok, result, combined)) pendingNudges.delete(id)
        else if ((turns.get(id) ?? "") === turnAtCall) pendingNudges.set(id, combined)
      }
      notify(out?.systemMessage)
    })
  } catch {
    /* hook not available on this OpenCode release */
  }

  const controller = new AbortController()
  ;(async () => {
    try {
      for await (const ev of ctx.event.subscribe({ signal: controller.signal })) {
        const t: string = ev?.type
        const p = ev?.properties ?? ev?.data ?? ev
        if (!t?.startsWith("session.")) continue
        const id: string = p?.sessionID ?? p?.session_id ?? p?.info?.id
        if (!id) continue
        if (t === "session.step.started") {
          const m = assistant(id, p.assistantMessageID)
          m.info.modelID = p.model?.id ?? p.model?.modelID ?? m.info.modelID
        } else if (t === "session.step.ended") {
          const m = assistant(id, p.assistantMessageID)
          m.info.cost = p.cost ?? 0
          m.info.tokens = p.tokens
          bumpQuiet(id)
        } else if (t === "session.tool.input.started") {
          names.set(p.id, { sessionID: id, name: p.name })
        } else if (t === "session.tool.called") {
          const m = assistant(id, p.assistantMessageID)
          const name = names.get(p.id)?.name ?? ""
          names.delete(p.id)
          m.parts.push({
            type: "tool",
            callID: p.id,
            tool: name,
            state: { status: "running", input: p.input ?? {} },
          })
        } else if (t === "session.tool.success" || t === "session.tool.failed") {
          const m = assistant(id, p.assistantMessageID)
          const part = toolPart(m, p.id)
          if (part) {
            part.state = t === "session.tool.success"
              ? {
                  status: "completed",
                  input: part.state?.input ?? {},
                  output: textOf(p.content),
                  metadata: p.metadata ?? {},
                }
              : {
                  status: "error",
                  input: part.state?.input ?? {},
                  error: String(p.error?.message ?? p.content?.toString?.() ?? textOf(p.content)),
                }
          }
        } else if (/^session\.execution\.(succeeded|failed|interrupted)$/.test(t)) {
          await closeTurn(id, t === "session.execution.succeeded")
        } else if (t === "session.idle") {
          await closeTurn(id, true)
        } else if (t === "session.deleted") {
          await end(id, "deleted", true)
        }
      }
    } catch {
      /* fail open on stream errors */
    }
  })()

  return () => {
    controller.abort()
    for (const timer of quiet.values()) clearTimeout(timer)
    quiet.clear()
    process.off("exit", onExit)
  }
}

export default {
  id: "minimizertoken",
  setup,
}
