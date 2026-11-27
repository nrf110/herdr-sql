const ANSI = `SELECT DISTINCT FROM WHERE JOIN INNER LEFT RIGHT FULL OUTER CROSS ON USING
AS GROUP BY HAVING ORDER ASC DESC NULLS FIRST LAST UNION ALL INTERSECT EXCEPT
WITH RECURSIVE VALUES INSERT INTO UPDATE SET DELETE CREATE ALTER DROP TABLE VIEW INDEX
PRIMARY KEY FOREIGN REFERENCES UNIQUE CHECK DEFAULT NOT NULL IS AND OR IN BETWEEN LIKE
EXISTS CASE WHEN THEN ELSE END CAST COLLATE OFFSET FETCH ROW ROWS ONLY FOR
BEGIN COMMIT ROLLBACK SAVEPOINT RELEASE TRANSACTION TRUE FALSE COUNT SUM AVG MIN MAX
COALESCE NULLIF OVER PARTITION WINDOW RANGE CURRENT PRECEDING FOLLOWING`.split(/\s+/)
const NATIVE = {
  postgresql: `ILIKE RETURNING LATERAL MATERIALIZED CONFLICT DO NOTHING DISTINCT SERIAL
    BIGSERIAL BOOLEAN JSON JSONB ARRAY UNNEST EXPLAIN ANALYZE VACUUM TRUNCATE CASCADE
    RESTRICT TABLESAMPLE FILTER SIMILAR ANY SOME LIMIT`.split(/\s+/),
  sqlite: `PRAGMA WITHOUT ROWID RETURNING REPLACE CONFLICT ABORT FAIL IGNORE AUTOINCREMENT
    ATTACH DETACH DATABASE VACUUM EXPLAIN QUERY PLAN GLOB REGEXP MATCH STRICT IF TEMP
    TEMPORARY TRIGGER BEFORE AFTER INSTEAD OF RAISE INDEXED LIMIT`.split(/\s+/).concat('WITHOUT ROWID'),
}
const CLAUSE_END = new Set('WHERE GROUP HAVING ORDER LIMIT OFFSET FETCH RETURNING WINDOW QUALIFY UNION INTERSECT EXCEPT SET VALUES FOR'.split(' '))
const ALIAS_END = new Set([...CLAUSE_END, ...'AS JOIN INNER LEFT RIGHT FULL OUTER CROSS NATURAL ON USING TABLESAMPLE INDEXED NOT WITH'.split(' ')])
const RESERVED = new Set([...ANSI, ...NATIVE.postgresql, ...NATIVE.sqlite, ...ALIAS_END])
const SET_OPERATORS = new Set(['UNION', 'INTERSECT', 'EXCEPT'])
const LETTER = /[a-zA-Z_\u0080-\uFFFF]/
const WORD = /[a-zA-Z_0-9$\u0080-\uFFFF]/
const identifier = token => token?.kind === 'word' || token?.kind === 'identifier'
const keyword = token => token?.kind === 'word' ? token.value.toUpperCase() : ''
const symbol = (token, char) => token?.kind === 'symbol' && token.value === char

function tokenize(text, engine) {
  const tokens = []
  const pg = engine === 'postgresql'
  let i = 0
  const add = (kind, start, value, closed = true, delimiter = '') => {
    tokens.push({ kind, start, end: i, value, closed, delimiter })
  }
  function quoted(start, delimiter, kind, escapes = false) {
    i++
    let value = '', closed = false
    while (i < text.length) {
      const ch = text[i++]
      if (ch === delimiter) {
        if (delimiter !== ']' && text[i] === delimiter) { value += delimiter; i++; continue }
        closed = true
        break
      }
      if (escapes && ch === '\\' && i < text.length) value += text[i++]
      else value += ch
    }
    add(kind, start, value, closed, delimiter)
  }
  while (i < text.length) {
    const start = i, ch = text[i], next = text[i + 1]
    if (/\s/.test(ch)) { i++; continue }
    if (ch === '-' && next === '-') {
      i += 2
      while (i < text.length && text[i] !== '\r' && text[i] !== '\n') i++
      add('comment', start, '', false)
    } else if (ch === '/' && next === '*') {
      i += 2
      let depth = 1
      while (i < text.length && depth) {
        if (text.startsWith('*/', i)) { depth--; i += 2 }
        else if (pg && text.startsWith('/*', i)) { depth++; i += 2 }
        else i++
      }
      add('comment', start, '', depth === 0)
    } else if (pg && ch === '$') {
      const tag = /^\$(?:[a-zA-Z_\u0080-\uFFFF][a-zA-Z_0-9\u0080-\uFFFF]*)?\$/.exec(text.slice(i))?.[0]
      if (tag) {
        const close = text.indexOf(tag, i + tag.length)
        i = close < 0 ? text.length : close + tag.length
        add('string', start, '', close >= 0)
      } else { i++; add('symbol', start, ch) }
    } else if (pg && /[Ee]/.test(ch) && next === "'") {
      i++
      quoted(start, "'", 'string', true)
    } else if (ch === "'") {
      quoted(start, ch, 'string')
    } else if (ch === '"' || (!pg && (ch === '`' || ch === '['))) {
      quoted(start, ch === '[' ? ']' : ch, 'identifier')
    } else if (LETTER.test(ch)) {
      i++
      while (i < text.length && WORD.test(text[i])) i++
      add('word', start, text.slice(start, i))
    } else if (/\d/.test(ch) || (ch === '.' && /\d/.test(next || ''))) {
      const number = /^(?:0[xX][0-9a-fA-F_]+|(?:[0-9][0-9_]*(?:\.[0-9_]*)?|\.[0-9_]+)(?:[eE][+-]?[0-9_]+)?)/.exec(text.slice(i))[0]
      i += number.length
      add('number', start, number)
    } else {
      i++
      add('symbol', start, ch)
    }
  }
  return tokens
}

function statement(tokens, caret) {
  let start = 0, depth = 0
  for (let i = 0; i < tokens.length; i++) {
    const token = tokens[i]
    if (symbol(token, '(')) depth++
    if (symbol(token, ')')) depth = Math.max(0, depth - 1)
    if (!depth && symbol(token, ';')) {
      if (token.start >= caret) return tokens.slice(start, i)
      start = i + 1
    }
  }
  return tokens.slice(start)
}

function editContext(text, tokens, caret) {
  const active = tokens.find(token => identifier(token) && token.start <= caret && caret <= token.end)
  const index = active ? tokens.indexOf(active) : tokens.findIndex(token => token.start >= caret)
  let head = index < 0 ? tokens.length : index
  const qualifiers = []
  while (symbol(tokens[head - 1], '.') && identifier(tokens[head - 2])) {
    qualifiers.unshift(tokens[head - 2])
    head -= 2
  }
  let prefix = active ? text.slice(active.start, caret) : ''
  if (active?.kind === 'identifier') {
    const delimiter = active.delimiter
    prefix = prefix.slice(1)
    if (active.closed && caret === active.end) prefix = prefix.slice(0, -1)
    if (delimiter !== ']') prefix = prefix.split(delimiter + delimiter).join(delimiter)
  }
  return { active, qualifiers, prefix, start: active?.start ?? caret, end: active?.end ?? caret,
    head: tokens[head], left: tokens[head - 1] }
}

function groups(tokens, length) {
  const root = { kind: 'group', start: 0, end: length + 1, children: [] }
  const stack = [root]
  for (const token of tokens) {
    const parent = stack[stack.length - 1]
    if (symbol(token, '(')) {
      const group = { kind: 'group', start: token.start, end: length + 1, children: [] }
      parent.children.push(group)
      stack.push(group)
    } else if (symbol(token, ')') && stack.length > 1) {
      stack.pop().end = token.end
    } else parent.children.push(token)
  }
  return root
}

function queryScopes(root, caret) {
  const scopes = [root]
  let group = root
  while (true) {
    group = group.children.find(token => token.kind === 'group' && token.start < caret && caret < token.end)
    if (!group) break
    if (['SELECT', 'WITH', 'VALUES', 'UPDATE', 'INSERT', 'DELETE'].includes(keyword(group.children[0]))) scopes.push(group)
  }
  return scopes
}

function setBranch(tokens, caret) {
  let start = 0
  for (let i = 0; i < tokens.length; i++) {
    if (!SET_OPERATORS.has(keyword(tokens[i]))) continue
    if (tokens[i].start >= caret) return tokens.slice(start, i)
    start = i + 1
    if (['ALL', 'DISTINCT'].includes(keyword(tokens[start]))) start++
  }
  return tokens.slice(start)
}

function cteNames(tokens) {
  if (keyword(tokens[0]) !== 'WITH') return []
  const names = []
  let i = keyword(tokens[1]) === 'RECURSIVE' ? 2 : 1
  while (identifier(tokens[i])) {
    names.push(tokens[i++])
    if (tokens[i]?.kind === 'group') i++
    if (keyword(tokens[i++]) !== 'AS') break
    if (keyword(tokens[i]) === 'NOT') i++
    if (keyword(tokens[i]) === 'MATERIALIZED') i++
    if (tokens[i++]?.kind !== 'group' || !symbol(tokens[i++], ',')) break
  }
  return names
}

function relationSlots(tokens) {
  const refs = [], slots = []
  let from = false
  for (let i = 0; i < tokens.length; i++) {
    const word = keyword(tokens[i])
    if (CLAUSE_END.has(word)) from = false
    const distinctFrom = keyword(tokens[i - 1]) === 'DISTINCT' &&
      (keyword(tokens[i - 2]) === 'IS' || keyword(tokens[i - 2]) === 'NOT' && keyword(tokens[i - 3]) === 'IS')
    const fromWord = word === 'FROM' && !distinctFrom
    if (!(fromWord || word === 'JOIN' && from || word === 'UPDATE' && i === 0 ||
        word === 'INTO' && keyword(tokens[0]) === 'INSERT' || from && symbol(tokens[i], ','))) continue
    from = fromWord || from
    let j = i + 1
    while (['ONLY', 'LATERAL'].includes(keyword(tokens[j]))) j++
    slots.push({ before: tokens[j - 1], head: tokens[j] })
    let schema, name, unresolved = false
    if (tokens[j]?.kind === 'group') { unresolved = true; j++ }
    else if (identifier(tokens[j]) && !CLAUSE_END.has(keyword(tokens[j]))) {
      name = tokens[j++]
      if (symbol(tokens[j], '.')) {
        if (!identifier(tokens[j + 1])) continue
        schema = name
        name = tokens[j + 1]
        j += 2
      }
      if (tokens[j]?.kind === 'group' && word !== 'INTO') { unresolved = true; j++ }
    } else continue
    let alias
    if (keyword(tokens[j]) === 'AS') {
      if (identifier(tokens[j + 1])) alias = tokens[j + 1]
    } else if (identifier(tokens[j]) && !ALIAS_END.has(keyword(tokens[j]))) alias = tokens[j]
    if (name || alias) refs.push({ schema, name, alias, unresolved })
  }
  return { refs, slots }
}

const foldIdentifier = name => name.replace(/[A-Z]/g, ch => ch.toLowerCase())

function tokenName(token, engine) {
  return token.kind === 'word' && engine === 'postgresql' ? foldIdentifier(token.value) : token.value
}

function nameMatches(name, token, engine) {
  if (!token) return false
  const value = tokenName(token, engine)
  return engine === 'sqlite' ? foldIdentifier(name) === foldIdentifier(value) : name === value
}

function quoteName(name, engine, force = false) {
  const bare = engine === 'postgresql' ? /^[a-z_][a-z0-9_]*$/ : /^[a-zA-Z_][a-zA-Z_0-9]*$/
  if (!force && bare.test(name) && !RESERVED.has(name.toUpperCase())) return name
  return '"' + name.replace(/"/g, '""') + '"'
}

function catalog(schemas, objects, describe, engine) {
  let names
  const cache = new Map()
  const namespaces = () => names ??= Promise.resolve(schemas())
  async function inSchema(schema) {
    if (!cache.has(schema)) cache.set(schema, Promise.resolve(objects(schema)))
    return cache.get(schema)
  }
  async function all() {
    return (await Promise.all((await namespaces()).map(inSchema))).flat()
  }
  async function findSchema(token) {
    return (await namespaces()).find(name => nameMatches(name, token, engine))
  }
  async function relation(schema, name) {
    let list
    if (schema) {
      const actual = await findSchema(schema)
      if (actual === undefined) return null
      list = await inSchema(actual)
    } else list = await all()
    const matches = list.filter(object => nameMatches(object.name, name, engine))
    return matches.length === 1 ? matches[0] : null
  }
  return { namespaces, inSchema, all, findSchema, relation, describe }
}

export async function complete({ text, caret, engine, dialect, schemas, objects, describe }) {
  caret = Math.max(0, Math.min(text.length, caret))
  const scanned = tokenize(text, engine)
  if (scanned.some(token => ['comment', 'string', 'number'].includes(token.kind) &&
      token.start < caret && (caret < token.end || caret === token.end && (!token.closed || token.kind === 'number')))) return []
  const tokens = statement(scanned.filter(token => token.kind !== 'comment'), caret)
  const edit = editContext(text, tokens, caret)
  const scopes = queryScopes(groups(tokens, text.length), caret)
  const scope = scopes[scopes.length - 1]
  const { refs, slots } = relationSlots(setBranch(scope.children, caret))
  const ctes = scopes.flatMap(group => cteNames(group.children))
  const relationPosition = slots.some(slot => edit.head === slot.head && edit.left === slot.before)
  const forceQuoted = edit.active?.kind === 'identifier'
  const api = catalog(schemas, objects, describe, engine)
  const suggestions = []
  const lowerPrefix = edit.prefix.toLowerCase()
  const add = (label, detail, insert) => {
    if (label.toLowerCase().startsWith(lowerPrefix)) {
      suggestions.push({ label, detail, start: edit.start, end: edit.end, insert })
    }
  }
  const quote = (name, force = false) => quoteName(name, engine, force)
  const qualifiedName = object => quote(object.schema) + '.' + quote(object.name, forceQuoted)
  const relationDetail = object => `${object.schema}.${object.name} · ${object.kind}`
  const shadowed = ref => !ref.schema && ctes.some(token => nameMatches(tokenName(token, engine), ref.name, engine))
  async function resolve(ref) {
    if (ref.unresolved || !ref.name || shadowed(ref)) return null
    return api.relation(ref.schema, ref.name)
  }
  async function addRelations(schema) {
    const list = schema === undefined ? await api.all() : await api.inSchema(schema)
    const counts = new Map()
    const key = name => engine === 'sqlite' ? foldIdentifier(name) : name
    for (const item of list) counts.set(key(item.name), (counts.get(key(item.name)) || 0) + 1)
    for (const item of list) {
      const ambiguous = schema === undefined && (counts.get(key(item.name)) > 1 || ctes.some(token => nameMatches(item.name, token, engine)))
      add(item.name, relationDetail(item), ambiguous ? qualifiedName(item) : quote(item.name, forceQuoted))
    }
  }
  const columnMatches = column => column.name.toLowerCase().startsWith(lowerPrefix)
  async function addColumns(object) {
    const result = await api.describe(object.schema, object.name)
    for (const column of result.columns) add(column.name, relationDetail(object), quote(column.name, forceQuoted))
  }

  if (relationPosition) {
    if (edit.qualifiers.length === 0) await addRelations()
    else if (edit.qualifiers.length === 1) {
      const schema = await api.findSchema(edit.qualifiers[0])
      if (schema !== undefined) await addRelations(schema)
    }
  } else if (edit.qualifiers.length) {
    const [first, second] = edit.qualifiers
    if (edit.qualifiers.length === 1) {
      const matches = refs.filter(ref => {
        const visible = ref.alias || ref.name
        return visible && nameMatches(tokenName(visible, engine), first, engine)
      })
      if (matches.length === 1) {
        const object = await resolve(matches[0])
        if (object) await addColumns(object)
      } else if (!matches.length) {
        const schema = await api.findSchema(first)
        if (schema !== undefined) await addRelations(schema)
        else if (!refs.length && !ctes.some(token => nameMatches(tokenName(token, engine), first, engine))) {
          const object = await api.relation(null, first)
          if (object) await addColumns(object)
        }
      }
    } else if (edit.qualifiers.length === 2) {
      if (!refs.length) {
        const object = await api.relation(first, second)
        if (object) await addColumns(object)
      } else {
        const candidates = refs.filter(ref => !ref.alias && ref.name &&
          nameMatches(tokenName(ref.name, engine), second, engine))
        const matches = (await Promise.all(candidates.map(resolve))).filter(object =>
          object && nameMatches(object.schema, first, engine))
        if (matches.length === 1) await addColumns(matches[0])
      }
    }
  } else {
    const resolved = await Promise.all(refs.map(async ref => {
      const object = await resolve(ref)
      return object ? { ref, object, columns: (await api.describe(object.schema, object.name)).columns } : null
    }))
    const entries = resolved.filter(Boolean)
    const counts = new Map()
    const key = name => engine === 'sqlite' ? foldIdentifier(name) : name
    for (const entry of entries) for (const column of entry.columns) {
      if (columnMatches(column)) counts.set(key(column.name), (counts.get(key(column.name)) || 0) + 1)
    }
    for (const { ref, object, columns } of entries) {
      const visible = ref.alias || ref.name
      const collisions = refs.filter(other => (other.alias || other.name) && nameMatches(tokenName(other.alias || other.name, engine), visible, engine))
      let qualifier = ref.alias ? quote(tokenName(ref.alias, engine), ref.alias.kind === 'identifier') : quote(object.name)
      if (collisions.length > 1 && !ref.alias) qualifier = quote(object.schema) + '.' + quote(object.name)
      for (const column of columns) {
        let insertion = quote(column.name, forceQuoted)
        if (counts.get(key(column.name)) > 1) {
          if (collisions.length > 1 && ref.alias) continue
          insertion = qualifier + '.' + insertion
        }
        add(column.name, relationDetail(object), insertion)
      }
    }
    if (!forceQuoted) {
      const words = dialect === engine ? [...ANSI, ...(NATIVE[engine] || [])] : ANSI
      for (const word of new Set(words)) add(word, 'Keyword', word)
    }
  }
  const seen = new Set()
  return suggestions.filter(suggestion => {
    const key = JSON.stringify([suggestion.insert, suggestion.detail])
    if (seen.has(key)) return false
    seen.add(key)
    return true
  }).sort((a, b) => Number(b.label.startsWith(edit.prefix)) - Number(a.label.startsWith(edit.prefix))).slice(0, 30)
}
