// One-off generator for the differential fixtures in this crate.
//
// It drives the real Scintilla harness (from show-unsaved-changes,
// https://github.com/rosebled/show-unsaved-changes, the TypeScript port this crate came
// from: `test/cpp/harness`, built by `test/cpp/build-harness.sh`) over each script and
// stores its output next to the script. Run it from `crates/change_history`:
//
//   node tests/generate_fixtures.mjs /path/to/show-unsaved-changes/test/cpp/harness
//
// It writes the expected output of the 13 scenarios and of 300 ASCII fuzz scripts plus
// 40 fuzz scripts with multi-byte UTF-8 text. Positions in the scripts are byte offsets,
// which is the unit both the harness and the Rust port use.
import {execFileSync} from 'node:child_process'
import {existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync} from 'node:fs'
import path from 'node:path'
import {fileURLToPath} from 'node:url'

const here = path.dirname(fileURLToPath(import.meta.url))
const harness = process.argv[2]

if (!harness || !existsSync(harness)) {
    console.error('usage: node tests/generate_fixtures.mjs <path-to-scintilla-harness>')
    process.exit(1)
}

const escape = (text) => text.replace(/[\n\r\t\\]/g, (character) => {
    switch (character) {
    case '\n': return '\\n'
    case '\r': return '\\r'
    case '\t': return '\\t'
    default: return '\\\\'
    }
})

// Same PRNG as the TypeScript project's fuzz.mjs, so the ASCII scripts are the ones its
// differential test used.
const mulberry32 = (seed) => {
    let state = seed >>> 0

    return () => {
        state = (state + 0x6D2B79F5) >>> 0
        let t = state

        t = Math.imul(t ^ (t >>> 15), t | 1)
        t ^= t + Math.imul(t ^ (t >>> 7), t | 61)

        return ((t ^ (t >>> 14)) >>> 0) / 4294967296
    }
}

const letters = 'abcdefghij'

// Verbatim from the TypeScript project's test/fuzz.mjs: ASCII only, so UTF-16 offsets
// and byte offsets coincide.
function generateScript(seed, operations = 60) {
    const random = mulberry32(seed)
    const pick = (list) => list[Math.floor(random() * list.length)]
    const int = (max) => Math.floor(random() * (max + 1))
    const word = () => {
        let value = ''

        for (let index = int(3); index >= 0; index--) {
            value += pick(letters.split(''))
        }

        return value
    }
    const lineBreak = () => (random() < 0.5 ? '\n' : '\r\n')

    let text = `${word()}${lineBreak()}${word()}${lineBreak()}${word()}`

    const lines = [`# fuzz seed ${seed}`, `I 0 ${escape(text)}`, 'M']
    const done = [{position: 0, deleted: '', insert: text}]
    const undone = []

    const record = (group) => {
        done.push(group)
        undone.length = 0
    }

    const applyGroup = (group) => {
        text = text.slice(0, group.position) + group.insert + text.slice(group.position + group.deleted.length)
    }

    const revertGroup = (group) => {
        text = text.slice(0, group.position) + group.deleted + text.slice(group.position + group.insert.length)
    }

    for (let operation = 0; operation < operations; operation++) {
        const roll = random()

        if (roll < 0.34) {
            const position = int(text.length)
            const value = random() < 0.3 ? lineBreak() : word()
            const group = {position, deleted: '', insert: value}

            lines.push(`I ${position} ${escape(value)}`)
            applyGroup(group)
            record(group)
        } else if (roll < 0.6) {
            if (!text.length) {
                continue
            }

            const position = int(text.length - 1)
            const length = 1 + int(Math.min(4, text.length - position) - 1)
            const group = {position, deleted: text.slice(position, position + length), insert: ''}

            lines.push(`D ${position} ${length}`)
            applyGroup(group)
            record(group)
        } else if (roll < 0.72) {
            const position = int(text.length)
            const length = text.length ? int(Math.min(3, text.length - position)) : 0
            const value = random() < 0.3 ? lineBreak() : word()
            const group = {position, deleted: text.slice(position, position + length), insert: value}

            lines.push(`F ${position} ${length} ${escape(value)}`)
            applyGroup(group)
            record(group)
        } else if (roll < 0.84) {
            const groups = 1 + int(2)

            lines.push(`U ${groups}`)

            for (let count = 0; count < groups && done.length; count++) {
                const group = done.pop()

                revertGroup(group)
                undone.push(group)
            }
        } else if (roll < 0.92) {
            const groups = 1 + int(2)

            lines.push(`R ${groups}`)

            for (let count = 0; count < groups && undone.length; count++) {
                const group = undone.pop()

                applyGroup(group)
                done.push(group)
            }
        } else if (roll < 0.985) {
            lines.push('S')
        } else {
            lines.push('C')
            done.length = 0
            undone.length = 0
        }

        if (random() < 0.25) {
            lines.push('M')
        }
    }

    lines.push('M', `T ${escape(text)}`)

    return {script: lines.join('\n') + '\n', text}
}

// Byte-aware variant: the text is a list of characters and every edit happens on a
// character boundary, but the script records positions and lengths in bytes. Undo and
// redo are applied in stack order, so a group's stored byte position is always valid
// when the group is reached.
const byteLength = (character) => Buffer.byteLength(character, 'utf8')

function generateByteScript(seed, operations = 60) {
    const random = mulberry32(seed)
    const pick = (list) => list[Math.floor(random() * list.length)]
    const int = (max) => Math.floor(random() * (max + 1))
    const word = () => {
        const alphabet = random() < 0.5 ? [...letters, 'é', '€', '😀', 'ß'] : letters.split('')
        let value = ''

        for (let index = int(3); index >= 0; index--) {
            value += pick(alphabet)
        }

        return value
    }
    const lineBreak = () => (random() < 0.5 ? '\n' : '\r\n')
    const boundaries = (characters) => {
        const offsets = [0]
        let total = 0

        for (const character of characters) {
            total += byteLength(character)
            offsets.push(total)
        }

        return offsets
    }
    const charIndexAt = (characters, bytePosition) => {
        let total = 0

        for (let index = 0; index < characters.length; index++) {
            if (total === bytePosition) {
                return index
            }

            total += byteLength(characters[index])
        }

        return characters.length
    }

    let characters = Array.from(`${word()}${lineBreak()}${word()}${lineBreak()}${word()}`)
    const lines = [`# fuzz bytes seed ${seed}`, `I 0 ${escape(characters.join(''))}`, 'M']
    const done = [{position: 0, deleted: '', inserted: characters.join('')}]
    const undone = []

    const record = (group) => {
        done.push(group)
        undone.length = 0
    }

    for (let operation = 0; operation < operations; operation++) {
        const roll = random()

        if (roll < 0.34) {
            const offsets = boundaries(characters)
            const index = int(offsets.length - 1)
            const position = offsets[index]
            const value = random() < 0.3 ? lineBreak() : word()

            lines.push(`I ${position} ${escape(value)}`)
            characters.splice(index, 0, ...Array.from(value))
            record({position, deleted: '', inserted: value})
        } else if (roll < 0.6) {
            if (!characters.length) {
                continue
            }

            const offsets = boundaries(characters)
            const index = int(characters.length - 1)
            const count = 1 + int(Math.min(4, characters.length - index) - 1)
            const deleted = characters.slice(index, index + count).join('')

            lines.push(`D ${offsets[index]} ${offsets[index + count] - offsets[index]}`)
            characters.splice(index, count)
            record({position: offsets[index], deleted, inserted: ''})
        } else if (roll < 0.72) {
            const offsets = boundaries(characters)
            const index = int(characters.length)
            const count = characters.length ? int(Math.min(3, characters.length - index)) : 0
            const deleted = characters.slice(index, index + count).join('')
            const value = random() < 0.3 ? lineBreak() : word()

            lines.push(`F ${offsets[index]} ${offsets[index + count] - offsets[index]} ${escape(value)}`)
            characters.splice(index, count, ...Array.from(value))
            record({position: offsets[index], deleted, inserted: value})
        } else if (roll < 0.84) {
            const groups = 1 + int(2)

            lines.push(`U ${groups}`)

            for (let count = 0; count < groups && done.length; count++) {
                const group = done.pop()
                const index = charIndexAt(characters, group.position)

                characters.splice(index, Array.from(group.inserted).length, ...Array.from(group.deleted))
                undone.push(group)
            }
        } else if (roll < 0.92) {
            const groups = 1 + int(2)

            lines.push(`R ${groups}`)

            for (let count = 0; count < groups && undone.length; count++) {
                const group = undone.pop()
                const index = charIndexAt(characters, group.position)

                characters.splice(index, Array.from(group.deleted).length, ...Array.from(group.inserted))
                done.push(group)
            }
        } else if (roll < 0.985) {
            lines.push('S')
        } else {
            lines.push('C')
            done.length = 0
            undone.length = 0
        }

        if (random() < 0.25) {
            lines.push('M')
        }
    }

    lines.push('M', `T ${escape(characters.join(''))}`)

    return {script: lines.join('\n') + '\n'}
}

const runHarness = (scriptPath) => execFileSync(harness, [scriptPath], {
    encoding: 'utf8',
    maxBuffer: 16 * 1024 * 1024,
})

const writeFixture = (scriptPath, script) => {
    writeFileSync(scriptPath, script)
    writeFileSync(scriptPath.replace(/\.script$/, '.expected'), runHarness(scriptPath))
}

let count = 0

for (const name of readdirSync(path.join(here, 'scenarios')).filter((file) => file.endsWith('.script')).sort()) {
    const scriptPath = path.join(here, 'scenarios', name)

    writeFileSync(scriptPath.replace(/\.script$/, '.expected'), runHarness(scriptPath))
    count++
}

const fixtures = path.join(here, 'fixtures')

mkdirSync(fixtures, {recursive: true})

for (let seed = 1; seed <= 300; seed++) {
    const name = `fuzz-${String(seed).padStart(3, '0')}`
    const {script} = generateScript(seed)

    writeFixture(path.join(fixtures, `${name}.script`), script)
    count++
}

for (let seed = 1; seed <= 40; seed++) {
    const name = `fuzz-bytes-${String(seed).padStart(3, '0')}`
    const {script} = generateByteScript(seed)

    writeFixture(path.join(fixtures, `${name}.script`), script)
    count++
}

// A few of the byte scripts also record every edition / deletion bit, so the port's
// debug output (positions in bytes) is compared as well.
for (let seed = 1; seed <= 5; seed++) {
    const name = `debug-bytes-${String(seed).padStart(3, '0')}`
    const {script} = generateByteScript(seed)

    writeFixture(path.join(fixtures, `${name}.script`), `${script}W\nX\nM\nT\n`)
    count++
}

// Line splitting with lone CR, CRLF and LF, which the fuzz generator never mixes.
const crScript = [
    '# lone \\r, CRLF and LF line splitting',
    'I 0 a\\rb\\r\\nc\\rd\\ne',
    'M',
    'W',
    'X',
    'S',
    'I 2 X',
    'D 4 2',
    'M',
    'W',
    'X',
    'U 2',
    'W',
    'F 2 1 \\r',
    'M',
    'W',
    'X',
    'T',
].join('\n') + '\n'

writeFixture(path.join(fixtures, 'debug-cr.script'), crScript)
count++

console.log(`wrote ${count} fixtures using ${harness}`)
