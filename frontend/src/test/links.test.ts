/**
 * Every path on Minerva's host written into the frontend or the backend
 * leads somewhere: an SPA page, a file in `public/`, or a backend endpoint
 * (see `brokenReason`). An interpolated value (`${id}`, `{token}`,
 * `$workspaceId`) may fill any one segment, so
 * `/workspaces/${id}/conversations/new` is checked as a path.
 *
 * The tests that render pages (`routes.test.tsx`, `pages.a11y.test.tsx`)
 * check the links those pages actually draw, values included; this scan
 * covers code no test renders and the URLs the backend hands out
 * (redirects, invite links, LTI launches).
 *
 * A path-like string that is not a link (a file path, an external API's
 * path) goes in the allowlist below with the reason.
 */
import fs from "node:fs"
import path from "node:path"
import ts from "typescript"
import { describe, expect, it } from "vitest"

import { HOLE, REPO, brokenReason } from "./links"

interface Found {
  where: string
  literal: string
  path: string
}

/** A request to the backend: checked against its router (see `api-paths.json`). */
interface ApiCall {
  file: string
  /** Upper-case HTTP method, or `*` when the code does not say. */
  method: string
  path: string
}

function walk(dir: string, keep: (p: string) => boolean, skipDirs: string[], acc: string[] = []) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name)
    if (e.isDirectory()) {
      if (!skipDirs.includes(e.name)) walk(p, keep, skipDirs, acc)
    } else if (keep(p)) acc.push(p)
  }
  return acc
}

// ── Frontend ────────────────────────────────────────────────────────────

/** String methods whose argument is a fragment to look for, not a link. */
const STRING_OPS = new Set([
  "startsWith", "endsWith", "includes", "split", "indexOf", "lastIndexOf",
  "replace", "replaceAll", "match", "test",
])
/** Calls whose path argument the callee prefixes, with the method they send. */
const API_CALLS: Record<string, { prefix: string; method: string }> = {
  "api.get": { prefix: "/api", method: "GET" },
  "api.post": { prefix: "/api", method: "POST" },
  "api.put": { prefix: "/api", method: "PUT" },
  "api.patch": { prefix: "/api", method: "PATCH" },
  "api.delete": { prefix: "/api", method: "DELETE" },
  "api.upload": { prefix: "/api", method: "POST" },
  embedGet: { prefix: "/api/embed", method: "GET" },
  embedPost: { prefix: "/api/embed", method: "POST" },
}
/** JSX props a component hands to `api.*` (`ModelCatalogCard`). */
const API_PATH_PROPS = new Set(["enabledPath", "defaultPath", "benchmarkPath"])

/** `fetch(url, { method: "POST" })`: the method, GET when not given. */
function fetchMethod(call: ts.CallExpression): string {
  const opts = call.arguments[1]
  if (opts && ts.isObjectLiteralExpression(opts)) {
    for (const prop of opts.properties) {
      if (ts.isPropertyAssignment(prop) && prop.name.getText() === "method") {
        return ts.isStringLiteral(prop.initializer) ? prop.initializer.text.toUpperCase() : "*"
      }
    }
  }
  return "GET"
}

function calleeName(call: ts.CallExpression): string {
  const e = call.expression
  if (ts.isIdentifier(e)) return e.text
  if (ts.isPropertyAccessExpression(e)) {
    return ts.isIdentifier(e.expression) ? `${e.expression.text}.${e.name.text}` : `.${e.name.text}`
  }
  return ""
}

/** The TypeScript program over the app, for the types of interpolated values. */
function appProgram(files: string[]) {
  const configPath = path.join(REPO, "frontend/tsconfig.app.json")
  const { config } = ts.readConfigFile(configPath, ts.sys.readFile)
  const { options } = ts.parseJsonConfigFileContent(config, ts.sys, path.dirname(configPath))
  return ts.createProgram(files, options)
}

/**
 * What an interpolated value can be: each member of a string literal union
 * (`limitAction: "continue" | "branch"`), or a hole for anything else.
 */
function valuesOf(checker: ts.TypeChecker, expr: ts.Expression): string[] {
  const type = checker.getTypeAtLocation(expr)
  const members = type.isUnion() ? type.types : [type]
  return members.every((t) => t.isStringLiteral())
    ? members.map((t) => (t as ts.StringLiteralType).value)
    : [HOLE]
}

function frontendPaths(apis: ApiCall[]): Found[] {
  const src = path.join(REPO, "frontend/src")
  const files = walk(
    src,
    (p) => /\.tsx?$/.test(p) && !/\.test\.tsx?$|\.d\.ts$|routeTree\.gen\.ts$/.test(p),
    ["test"],
  )
  const program = appProgram(files)
  const checker = program.getTypeChecker()
  const found: Found[] = []
  for (const file of files) {
    const sf = program.getSourceFile(file)!
    const visit = (n: ts.Node) => {
      let texts: string[] = []
      // A request wrapper (`/api/embed${path}`) is not an endpoint itself.
      let wrapper = false
      if (ts.isStringLiteral(n) || ts.isNoSubstitutionTemplateLiteral(n)) texts = [n.text]
      else if (ts.isTemplateExpression(n)) {
        wrapper = n.templateSpans.some((s) => /^(path|url)$/.test(s.expression.getText()))
        // A query string or hash spliced in (`${location.searchStr}`) is
        // not part of the path.
        texts = [n.head.text]
        for (const span of n.templateSpans) {
          const values = /(search|searchStr|hash)$/.test(span.expression.getText())
            ? [""]
            : valuesOf(checker, span.expression)
          texts = texts.flatMap((t) => values.map((v) => t + v + span.literal.text))
        }
      }
      for (const text of texts) {
        if (!text.startsWith("/") || text.startsWith("//")) continue
        // Climb out of `cond ? "/a" : "/b"`, `x ?? "/a"` and parentheses to
        // the expression the value ends up in.
        let arg: ts.Node = n
        while (
          ts.isParenthesizedExpression(arg.parent) ||
          ts.isAsExpression(arg.parent) ||
          (ts.isConditionalExpression(arg.parent) && arg.parent.condition !== arg) ||
          (ts.isBinaryExpression(arg.parent) &&
            [ts.SyntaxKind.QuestionQuestionToken, ts.SyntaxKind.BarBarToken].includes(arg.parent.operatorToken.kind))
        ) {
          arg = arg.parent
        }
        const p = arg.parent
        const call = ts.isCallExpression(p) && p.arguments[0] === arg ? calleeName(p) : ""
        const prop = ts.isJsxAttribute(p) ? p.name.getText() : ""
        const file_ = path.relative(REPO, file)
        let api: ApiCall | null = null
        if (Object.hasOwn(API_CALLS, call)) {
          api = { file: file_, method: API_CALLS[call].method, path: API_CALLS[call].prefix + text }
        } else if (call.startsWith("api.")) {
          throw new Error(`${file_}: unknown api method ${call}, add it to API_CALLS`)
        } else if (API_PATH_PROPS.has(prop)) {
          api = { file: file_, method: "*", path: "/api" + text }
        } else if (call === "fetch") {
          api = { file: file_, method: fetchMethod(p as ts.CallExpression), path: text }
        } else if (/^\/(api|mcp)(\/|$)/.test(text)) {
          api = { file: file_, method: "*", path: text }
        }
        // `"/api"` alone is the client's base, not an endpoint.
        if (api && !wrapper && api.path !== "/api") apis.push(api)
        const skip =
          api !== null ||
          ts.isImportDeclaration(p) ||
          call === "createFileRoute" ||
          ts.isExportDeclaration(p) ||
          (ts.isCallExpression(p) && STRING_OPS.has(call.split(".").pop()!))
        if (!skip) {
          const line = sf.getLineAndCharacterOfPosition(n.getStart()).line + 1
          found.push({
            where: `${file_}:${line}`,
            literal: n.getText(),
            // Typed route paths (`/workspaces/$workspaceId`) get the sample too.
            path: text.replace(/\/\$[A-Za-z_]*(?=\/|$)/g, `/${HOLE}`),
          })
        }
      }
      ts.forEachChild(n, visit)
    }
    visit(sf)
  }
  return found
}

// ── Backend ─────────────────────────────────────────────────────────────

interface RustString {
  value: string
  start: number
  end: number
}

/**
 * Every string literal in a Rust file outside comments, plus the source
 * with literals and comments blanked (for brace matching).
 */
function lexRust(src: string): { strings: RustString[]; masked: string } {
  const strings: RustString[] = []
  const masked = src.split("")
  const blank = (from: number, to: number) => {
    for (let k = from; k < to; k++) if (masked[k] !== "\n") masked[k] = " "
  }
  const ident = (k: number) => /[A-Za-z0-9_]/.test(src[k] ?? "")
  let i = 0
  while (i < src.length) {
    const c = src[i]
    const d = src[i + 1]
    if (c === "/" && d === "/") {
      const e = src.indexOf("\n", i)
      const end = e < 0 ? src.length : e
      blank(i, end)
      i = end
    } else if (c === "/" && d === "*") {
      let depth = 1
      let j = i + 2
      while (j < src.length && depth) {
        if (src[j] === "/" && src[j + 1] === "*") {
          depth++
          j += 2
        } else if (src[j] === "*" && src[j + 1] === "/") {
          depth--
          j += 2
        } else j++
      }
      blank(i, j)
      i = j
    } else if (c === "'") {
      // A char literal; a lifetime has no closing quote.
      const m = /^'(?:\\(?:u\{[0-9a-fA-F]+\}|x[0-9a-fA-F]{2}|.)|[^\\'])'/u.exec(src.slice(i, i + 16))
      if (m) blank(i, i + m[0].length)
      i += m ? m[0].length : 1
    } else {
      const raw = ident(i - 1) ? null : /^[bc]?r(#*)"/.exec(src.slice(i, i + 40))
      if (raw) {
        const close = `"${raw[1]}`
        const from = i + raw[0].length
        const to = src.indexOf(close, from)
        strings.push({ value: src.slice(from, to), start: i, end: to + close.length })
        blank(i, to + close.length)
        i = to + close.length
      } else if (c === '"' || (/[bc]/.test(c) && d === '"' && !ident(i - 1))) {
        let j = c === '"' ? i + 1 : i + 2
        let value = ""
        while (j < src.length && src[j] !== '"') {
          if (src[j] === "\\") {
            const e = src[j + 1]
            j += 2
            if (e === "\n") while (/\s/.test(src[j])) j++
            else value += e === "n" ? "\n" : e === "t" ? "\t" : e
          } else value += src[j++]
        }
        strings.push({ value, start: i, end: j + 1 })
        blank(i, j + 1)
        i = j + 1
      } else i++
    }
  }
  return { strings, masked: masked.join("") }
}

/** Spans of items under `#[cfg(test)]`: test code builds no real links. */
function testSpans(masked: string): Array<[number, number]> {
  const spans: Array<[number, number]> = []
  for (const m of masked.matchAll(/#\[cfg\(test\)\]/g)) {
    const from = m.index!
    const brace = masked.indexOf("{", from)
    const semi = masked.indexOf(";", from)
    if (semi >= 0 && (brace < 0 || semi < brace)) {
      spans.push([from, semi])
      continue
    }
    let depth = 0
    let j = brace
    for (; j < masked.length; j++) {
      if (masked[j] === "{") depth++
      else if (masked[j] === "}" && --depth === 0) break
    }
    spans.push([from, j])
  }
  return spans
}

/** Calls whose argument is a route definition, a JSON pointer or a fragment. */
const RUST_NOT_LINKS =
  /\.(route|nest|nest_service|route_service|pointer|pointer_mut|starts_with|ends_with|strip_prefix|strip_suffix|trim_start_matches|trim_end_matches|contains|split|find|replace)\(\s*$/

function backendPaths(apis: ApiCall[]): Found[] {
  const crates = path.join(REPO, "backend/crates")
  const files = walk(
    crates,
    (p) => p.endsWith(".rs") && path.basename(p) !== "build.rs",
    ["target", "tests", "examples", "benches"],
  )
  const found: Found[] = []
  for (const file of files) {
    const src = fs.readFileSync(file, "utf8")
    const { strings, masked } = lexRust(src)
    const spans = testSpans(masked)
    for (const s of strings) {
      if (spans.some(([a, b]) => s.start >= a && s.start <= b)) continue
      if (RUST_NOT_LINKS.test(src.slice(Math.max(0, s.start - 40), s.start))) continue
      let value = s.value
      // `format!("{}/lti/launch", base_url)`: a link once the base URL is
      // stripped. Any other leading placeholder is a directory.
      const lead = /^\{([A-Za-z_]*)\}(?=\/)/.exec(value)
      if (lead) {
        const arg = lead[1] || (/^\s*,\s*([^,)]+)/.exec(src.slice(s.end, s.end + 120))?.[1] ?? "")
        if (!/base/i.test(arg)) continue
        value = value.slice(lead[0].length)
      }
      if (!value.startsWith("/") || value.startsWith("//")) continue
      const literal = JSON.stringify(s.value)
      const holed = value.replace(/\{[^{}]*\}/g, HOLE)
      if (Object.hasOwn(API_BASES, literal)) {
        for (const { method, suffix, by } of API_BASES[literal]) {
          apis.push({ file: by, method, path: holed + suffix.replaceAll("{}", HOLE) })
        }
        continue
      }
      if (/^\/(api|mcp|\.well-known)(\/|$)/.test(value) && !Object.hasOwn(NOT_LINKS, literal)) {
        apis.push({ file: path.relative(REPO, file), method: "*", path: holed })
      }
      const line = src.slice(0, s.start).split("\n").length
      found.push({
        where: `${path.relative(REPO, file)}:${line}`,
        literal: JSON.stringify(s.value),
        path: value.replace(/\{[^{}]*\}/g, HOLE),
      })
    }
  }
  return found
}

// ── Not links ───────────────────────────────────────────────────────────

/**
 * Base URLs the backend hands to another program, which appends the
 * endpoint: each is checked as the requests that program makes.
 */
const API_BASES: Record<string, Array<{ method: string; suffix: string; by: string }>> = {
  '"{}/api/service/visual-extraction/workers/{token}"': [
    { method: "POST", suffix: "/next", by: "gpu/slide-ocr/worker.py" },
    { method: "POST", suffix: "/exit", by: "gpu/slide-ocr/worker.py" },
  ],
  // `format!("{base}/{route}/{token}")` in `next_item`, one per WorkItem URL.
  '"{}/api/service/visual-extraction"': [
    { method: "GET", suffix: "/source/{}", by: "gpu/slide-ocr/worker.py" },
    { method: "PUT", suffix: "/result/{}", by: "gpu/slide-ocr/worker.py" },
    { method: "POST", suffix: "/fail/{}", by: "gpu/slide-ocr/worker.py" },
  ],
}

/** Literal as written (Rust: the string value, JSON-quoted) to why it is not a link. */
const NOT_LINKS: Record<string, string> = {
  '"/proc/self/status"': "file read by memprobe",
  '"/sys/fs/cgroup/memory.max"': "cgroup v2 file",
  '"/sys/fs/cgroup/memory/memory.limit_in_bytes"': "cgroup v1 file",
  '"/etc/minerva/slurm/known_hosts"': "mounted secret file",
  '"/etc/minerva/slurm/id_ed25519"': "mounted secret file",
  '"/en"': "language segment of an su.se URL in the dev seed",
  '"/vart-su/styrning/regelboken/"': "path on medarbetare.su.se",
  '"{}/chat/completions"': "LLM provider endpoint",
  '"{}/v1/messages"': "LLM provider endpoint",
  '"{base}/responses"': "LLM provider endpoint",
  '"{base}/models"': "LLM provider endpoint",
  '"{base}/v1/models"': "LLM provider endpoint",
  '"{base}/{route}/{token}"': "visual extraction WorkItem URL, checked through API_BASES",
  '"/global-knowledge.resolved.json"': "build output file in OUT_DIR",
  '"{}/api/v1/courses/{}/files?per_page=100"': "Canvas LMS API",
  '"{}/api/v1/courses/{}/modules?include[]=items&per_page=100"': "Canvas LMS API",
  '"{}/api/v1/courses/{}/pages/{}"': "Canvas LMS API",
  '"{}/api/v1/courses?per_page=100"': "Canvas LMS API",
  '"{}/api/v1/files/{}"': "Canvas LMS API",
  '"{BASE}/mod/lti/auth.php"': "endpoint of the dev seed's fake Moodle",
  '"{BASE}/mod/lti/token.php"': "endpoint of the dev seed's fake Moodle",
  '"{BASE}/mod/lti/certs.php"': "endpoint of the dev seed's fake Moodle",
  '"{BASE}/mod/lti/services.php/CourseSection/{context_id}/bindings/1/memberships"':
    "endpoint of the dev seed's fake Moodle",
}

/**
 * One request shape per line: holes as `{}`, query strings dropped, a hole
 * spliced into a segment (`plans${qs}`) cut off with the rest.
 */
function apiSnapshot(apis: ApiCall[]): string {
  const byKey = new Map<string, Set<string>>()
  for (const a of apis) {
    let p = a.path.split(/[?#]/)[0]
    const glued = p.search(new RegExp(`[^/]${HOLE}`))
    if (glued >= 0) p = p.slice(0, glued + 1)
    const key = `${a.method} ${p.replaceAll(HOLE, "{}")}`
    if (!byKey.has(key)) byKey.set(key, new Set())
    byKey.get(key)!.add(a.file)
  }
  const rows = [...byKey.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([key, files]) => {
      const [method, ...rest] = key.split(" ")
      return { method, path: rest.join(" "), files: [...files].sort() }
    })
  return JSON.stringify(rows, null, 2) + "\n"
}

describe("paths on Minerva's host lead somewhere", () => {
  const apis: ApiCall[] = []
  const all = [...frontendPaths(apis), ...backendPaths(apis)]

  it("lists every backend request for the router test", async () => {
    // Read by `backend/crates/minerva-server/tests/api_paths.rs`, which
    // sends each one through the real router. Regenerate with
    // `npx vitest run src/test/links.test.ts -u`.
    expect(apis.length).toBeGreaterThan(100)
    await expect(apiSnapshot(apis)).toMatchFileSnapshot("./api-paths.json")
  })

  it("finds the links it is meant to check", () => {
    const literals = all.map((f) => f.literal)
    // One from each side, so a scanner that silently finds nothing fails.
    expect(literals).toContain('"/oauth/requests/{id}"')
    expect(literals).toContain('"/embed/courses/{}?token={}&lti_client_id={}"')
    expect(literals).toContain('"/data-handling"')
    expect(all.length).toBeGreaterThan(100)
  })

  it("every one resolves", () => {
    const broken = all.flatMap((f) => {
      if (f.literal in NOT_LINKS) return []
      const reason = brokenReason(f.path, { template: true })
      return reason ? [`${f.where}: ${f.literal} links to a non-existent page (${reason})`] : []
    })
    expect(broken, `Broken links:\n  ${broken.join("\n  ")}\n`).toEqual([])
  })

  it("every allowlist entry is still in use", () => {
    const literals = new Set(all.map((f) => f.literal))
    expect(Object.keys(NOT_LINKS).filter((l) => !literals.has(l))).toEqual([])
    const bases = new Set(apis.map((a) => a.file))
    for (const uses of Object.values(API_BASES)) for (const u of uses) expect(bases).toContain(u.by)
  })
})
