import assert from 'node:assert/strict'
import test from 'node:test'
import { addedLines, isDesktopSource, scanSkinSurfaces } from './skin-surface-policy.mjs'

const source = 'apps/native/desktop/src/workspace.rs'

test('reports only new direct RGB literals, including multiline and qualified calls', () => {
  const code = [
    'let baseline = rgb(0x101010);',
    'let a = gpui::rgba(',
    '    0x20_30_40_ffu32,',
    ');',
    'let b = rgb(color);',
    'let c = rgb(if dark { 0xffffff } else { 0x000000 });',
    'let d = rgb(/* semantic */ 0x303030);'
  ].join('\n')
  assert.deepEqual(scanSkinSurfaces(source, code, new Set([3, 5, 6, 7])), [
    { path: source, line: 3, literal: '0x20_30_40_ff' },
    { path: source, line: 7, literal: '0x303030' }
  ])
})

test('ignores comments, literals and test-only items, while scanning shared modules', () => {
  const code = [
    '// rgb(0x123456)',
    'let _ = r##"rgba(0x123456ff) and \"rgb(0x000)"##;',
    '/* nested /* rgb(0x123456) */ rgba(0x123456ff) */',
    '#[cfg(all(target_os = "macos", test))]',
    'mod tests { fn helper() { rgb(0x112233); } }',
    '#[::core::prelude::v1::test]',
    'fn fixture() { rgb(0x112233); }',
    '#[cfg(any(test, target_os = "windows"))]',
    'mod shared { fn view() { let _ = "rgb(0x00)"; rgb(0xffffff); } }'
  ].join('\n')
  assert.deepEqual(scanSkinSurfaces(source, code), [
    { path: source, line: 9, literal: '0xffffff' }
  ])
})

test('keeps the existing palette, renderer, branding and fixture exemptions narrow', () => {
  for (const suffix of [
    'skin_engine.rs', 'theme_tokens.rs', 'skin_poster.rs', 'provider_brand.rs',
    'history_tests.rs', 'tests/fixture.rs', 'examples/window.rs'
  ]) assert.equal(isDesktopSource(`apps/native/desktop/src/${suffix}`), false)
  assert.equal(isDesktopSource('apps/native/desktop/tests/render.rs'), false)
  assert.equal(isDesktopSource('apps/native/desktop/src/provider_settings.rs'), true)
})

test('reads single-line additions, replacements and deletion-only git hunks', () => {
  const diff = [
    '@@ -7,0 +8 @@',
    '+one',
    '@@ -20 +21,2 @@ fn element() {',
    '-previous',
    '+two',
    '+three',
    '@@ -30 +31,0 @@',
    '-old'
  ].join('\n')
  assert.deepEqual([...addedLines(diff)], [8, 21, 22])
})
