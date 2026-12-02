import { execFileSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { relative, resolve, sep } from 'node:path'
import { fileURLToPath } from 'node:url'

const desktopSource = 'apps/native/desktop/src/'
const excluded = new Set(['theme_tokens.rs', 'skin_engine.rs', 'skin_poster.rs', 'provider_brand.rs'])

export function isDesktopSource(path) {
  if (!path.startsWith(desktopSource) || !path.endsWith('.rs')) return false
  const parts = path.slice(desktopSource.length).split('/')
  return !parts.some(part => part === 'tests' || part === 'examples')
    && !excluded.has(parts.at(-1))
    && !/^(?:tests(?:_|\.rs$)|.*_tests?\.rs$)/.test(parts.at(-1))
}

// Preserve offsets and newlines so git's added line numbers still identify the source.
function rustCode(source) {
  const mask = text => text.replace(/[^\n]/g, ' ')
  const tokens = /\/\/[^\n]*|\/\*|(?:br|cr|r)(#*)"|(?:b|c)?"|(?:b)?'(?:[^'\\\n]|\\(?:u\{[\da-fA-F_]+\}|x[\da-fA-F]{2}|[^\n]))'/g
  let result = ''
  let end = 0
  for (let match; (match = tokens.exec(source));) {
    const start = match.index
    let stop = tokens.lastIndex
    if (match[0] === '/*') {
      let depth = 1
      while (depth && stop < source.length) {
        if (source.startsWith('/*', stop)) {
          depth++
          stop += 2
        } else if (source.startsWith('*/', stop)) {
          depth--
          stop += 2
        } else {
          stop++
        }
      }
    } else if (match[1] !== undefined) {
      const close = `"${match[1]}`
      const at = source.indexOf(close, stop)
      stop = at === -1 ? source.length : at + close.length
    } else if (match[0].endsWith('"')) {
      while (stop < source.length) {
        const char = source[stop++]
        if (char === '"') break
        if (char === '\\') stop++
      }
    }
    result += source.slice(end, start) + mask(source.slice(start, stop))
    end = stop
    tokens.lastIndex = stop
  }
  return result + source.slice(end)
}

function matchingEnd(code, start, open, close) {
  let depth = 1
  for (let i = start + 1; i < code.length; i++) {
    if (code[i] === open) depth++
    else if (code[i] === close && --depth === 0) return i
  }
  return code.length
}

function requiresTest(condition) {
  condition = condition.trim()
  if (condition === 'test') return true
  const group = /^(all|any)\s*\((.*)\)$/s.exec(condition)
  if (!group) return false
  const children = []
  let start = 0
  for (let i = 0; i < group[2].length; i++) {
    if (group[2][i] === '(') i = matchingEnd(group[2], i, '(', ')')
    else if (group[2][i] === ',') {
      children.push(group[2].slice(start, i))
      start = i + 1
    }
  }
  if (group[2].slice(start).trim()) children.push(group[2].slice(start))
  return children.length > 0 && (group[1] === 'all'
    ? children.some(requiresTest)
    : children.every(requiresTest))
}

function testItems(code) {
  const ranges = []
  const attributes = /#\s*\[\s*(?:(?:[\w:]+::)?test\b|cfg\s*\()/g
  for (let attr; (attr = attributes.exec(code));) {
    const bracket = code.indexOf('[', attr.index)
    const end = matchingEnd(code, bracket, '[', ']')
    const condition = /^cfg\s*\((.*)\)$/s.exec(code.slice(bracket + 1, end).trim())
    if (condition && !requiresTest(condition[1])) continue
    const item = /^(?:\s|#\s*\[[^\]]*\])*(?:pub(?:\([^)]*\))?\s+)?(?:(?:async|unsafe|const)\s+)*(?:mod|fn)\s+\w+[^;{]*\{/s
      .exec(code.slice(end + 1))
    if (!item) continue
    const start = end + item[0].length
    ranges.push([start, matchingEnd(code, start, '{', '}')])
  }
  return ranges
}

export function scanSkinSurfaces(path, source, changedLines) {
  if (!isDesktopSource(path)) return []
  const code = rustCode(source)
  const tests = testItems(code)
  const violations = []
  const call = /(?<![\p{ID_Continue}])rgba?\s*\(\s*(0x[\da-fA-F_]+)(?:[ui](?:8|16|32|64|128|size))?\s*,?\s*\)/gu
  for (let match; (match = call.exec(code));) {
    if (tests.some(([start, end]) => start <= match.index && match.index < end)) continue
    const line = code.slice(0, match.index).split('\n').length
    const literalOffset = match.index + match[0].indexOf(match[1])
    const literalLine = code.slice(0, literalOffset).split('\n').length
    if (changedLines && !changedLines.has(line) && !changedLines.has(literalLine)) continue
    violations.push({ path, line: literalLine, literal: match[1] })
  }
  return violations
}

export function addedLines(diff) {
  const lines = new Set()
  for (const hunk of diff.matchAll(/^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@/gm)) {
    const first = Number(hunk[1])
    const count = hunk[2] === undefined ? 1 : Number(hunk[2])
    for (let i = 0; i < count; i++) lines.add(first + i)
  }
  return lines
}

const git = args => execFileSync('git', args, { encoding: 'utf8', maxBuffer: 16 * 1024 * 1024 })
const gitPaths = args => git(args).split('\0').filter(Boolean)

function main(args) {
  const operands = args.filter(arg => arg !== '--changed')
  if (operands.some(arg => arg.startsWith('-'))) {
    console.error('Usage: node tooling/skin-surface-policy.mjs [--changed] [desktop source paths...]')
    process.exitCode = 2
    return
  }
  const paths = operands.map(path => relative(process.cwd(), resolve(path)).split(sep).join('/'))
  const changed = args.includes('--changed') || paths.length === 0
  const newPaths = changed
    ? new Set(gitPaths(['ls-files', '--others', '--exclude-standard', '-z', '--', desktopSource]))
    : new Set()
  const candidates = changed
    ? [
        ...gitPaths(['diff', 'HEAD', '--name-only', '--diff-filter=ACMRT', '-z', '--', desktopSource]),
        ...newPaths
      ].filter(path => paths.length === 0 || paths.includes(path))
    : paths
  const violations = [...new Set(candidates)].filter(isDesktopSource).flatMap(path => {
    const lines = changed && !newPaths.has(path)
      ? addedLines(git(['diff', 'HEAD', '--unified=0', '--no-ext-diff', '--no-color', '--', path]))
      : undefined
    return scanSkinSurfaces(path, readFileSync(path, 'utf8'), lines)
  })
  for (const { path, line, literal } of violations) {
    console.error(`${path}:${line}: hardcoded skin color ${literal}. Use skin.surface(SurfaceRole::...) or a skin semantic color.`)
  }
  if (violations.length) process.exitCode = 1
  else if (changed) console.log('Skin surface check passed (added lines vs HEAD and new source files; existing colors are the baseline).')
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2))
}
