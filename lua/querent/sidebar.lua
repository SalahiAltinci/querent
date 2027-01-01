--- The list of all connections, with what is in each database.
local async = require('querent.async')
local bar = require('querent.bar')
local client = require('querent.client')
local config = require('querent.config')
local connections = require('querent.connections')
local consoles = require('querent.consoles')
local events = require('querent.events')
local keys = require('querent.keys')
local picker = require('querent.picker')
local reopen = require('querent.reopen')
local sessions = require('querent.session')
local typing = require('querent.typing')
local util = require('querent.util')

local M = {}

local decorations = vim.api.nvim_create_namespace('querent.sidebar')

local buffer
--- What is open, by the path of the node.
local open = {}
--- What is known of each connection: `outline`, `loading` and `problem`, the details of
--- `relations`, and the contents of the database's own schemas, `system`.
local databases = {}
--- Files of the last time that can be opened again, as long as none is open.
local offers = {}
--- The node of each line, and the highlighted parts.
local nodes, marks = {}, {}

local GROUPS = {
  { 'tables', { table = true, partitionedTable = true, foreignTable = true } },
  { 'views', { view = true, materializedView = true } },
}

local function database(name)
  databases[name] = databases[name] or { relations = {}, system = {} }
  return databases[name]
end

-- Building the lines

--- The usual short names, because there is little room.
local function short_type(name)
  return (
    name
      :gsub('timestamp(%(?%d*%)?) with time zone', 'timestamptz%1')
      :gsub('timestamp(%(?%d*%)?) without time zone', 'timestamp%1')
      :gsub('time(%(?%d*%)?) without time zone', 'time%1')
      :gsub('character varying', 'varchar')
  )
end

M.short_type = short_type

--- Adds a line. `node.path` identifies it, and `node.opens` says that there is more inside.
local function add(depth, node, parts)
  local arrow = node.opens and (open[node.path] and '▾ ' or '▸ ') or '  '
  local text = ' ' .. ('  '):rep(depth) .. arrow
  local list = {}
  for _, part in ipairs(parts) do
    if part[2] then
      table.insert(list, { #text, #text + #part[1], part[2] })
    end
    text = text .. part[1]
  end
  node.depth = depth
  node.arrow = 1 + 2 * depth
  table.insert(nodes, node)
  marks[#nodes] = list
  node.text = text
end

local function note(depth, node, text, group)
  local width = math.max(20, (M.window() and vim.api.nvim_win_get_width(M.window()) or 34) - 4 - 2 * depth)
  for _, line in ipairs(util.wrap(text, width)) do
    add(depth, vim.tbl_extend('keep', { path = node.path .. '\0note', opens = false }, node, { note = true }), { { line, group } })
  end
end

local function arguments(routine)
  local list = {}
  for _, argument in ipairs(routine.arguments or {}) do
    if argument.mode ~= 'out' and argument.mode ~= 'table' then
      table.insert(list, argument.name and argument.name .. ' ' .. argument.type or argument.type)
    end
  end
  return ('(%s)'):format(table.concat(list, ', '))
end

--- Redis has no tables. Its catalog has the beginnings of the names of its keys instead.
local function has_keys(name)
  local rules = connections.rules(name)
  return rules ~= nil and rules.kind == 'redis'
end

--- What is inside of a table or view.
local function add_relation(depth, parent)
  local known = database(parent.connection).relations[parent.schema .. '\0' .. parent.name]
  if not known or not known.relation then
    note(depth, parent, known and known.problem or 'loading ...', known and known.problem and 'QuerentError' or 'QuerentDim')
    return
  end
  local relation = known.relation
  local function child(kind, name, more)
    return vim.tbl_extend('force', {
      path = ('%s\0%s\0%s'):format(parent.path, kind, name),
      connection = parent.connection,
      schema = parent.schema,
      relation = parent.name,
      name = name,
      kind = kind,
    }, more or {})
  end
  if #relation.columns == 0 and relation.comment then
    add(depth, { path = parent.path .. '\0note', connection = parent.connection, schema = parent.schema, relation = parent.name, note = true }, {
      { util.one_line(relation.comment), 'QuerentDim' },
    })
  end
  local primary, foreign = {}, {}
  for _, column in ipairs(relation.primaryKey and relation.primaryKey.columns or {}) do
    primary[column] = true
  end
  for _, key in ipairs(relation.foreignKeys or {}) do
    if #key.columns == 1 then
      foreign[key.columns[1]] = ('%s.%s'):format(key.targetRelation, key.targetColumns[1])
    end
  end
  local widest = 0
  for _, column in ipairs(relation.columns) do
    widest = math.max(widest, util.width(column.name))
  end
  widest = math.min(widest, 24)
  for _, column in ipairs(relation.columns) do
    local parts = {
      { column.name .. (' '):rep(widest - util.width(column.name)) },
      { ' ' .. short_type(column.type), 'QuerentDim' },
    }
    if primary[column.name] then
      table.insert(parts, { ' key', 'QuerentKey' })
    elseif not column.nullable then
      table.insert(parts, { ' not null', 'QuerentDim' })
    end
    if foreign[column.name] then
      table.insert(parts, { ' → ' .. foreign[column.name], 'QuerentKey' })
    end
    add(depth, child('column', column.name), parts)
  end
  local function group(title, list, show)
    if #list == 0 then
      return
    end
    local node = child('group', title, { opens = true })
    add(depth, node, { { title }, { ' ' .. #list, 'QuerentDim' } })
    if open[node.path] then
      for _, item in ipairs(list) do
        local its, parts = show(item)
        add(depth + 1, its, parts)
      end
    end
  end
  local all = {}
  if relation.primaryKey then
    table.insert(all, { 'primary key', relation.primaryKey })
  end
  for _, key in ipairs(relation.uniqueKeys or {}) do
    table.insert(all, { 'unique', key })
  end
  for _, key in ipairs(relation.foreignKeys or {}) do
    table.insert(all, { 'foreign key', key })
  end
  group('keys', all, function(item)
    local key = item[2]
    local text = ('%s (%s)'):format(item[1], table.concat(key.columns, ', '))
    if key.targetRelation then
      text = ('%s → %s (%s)'):format(text, key.targetRelation, table.concat(key.targetColumns, ', '))
    end
    return child('key', key.name or text), { { text }, { key.name and ' ' .. key.name or '', 'QuerentDim' } }
  end)
  group('indexes', relation.indexes or {}, function(index)
    local parts = {}
    for _, part in ipairs(index.parts) do
      table.insert(parts, part.column or part.expression)
    end
    return child('index', index.name),
      { { index.name }, { (' (%s)%s'):format(table.concat(parts, ', '), index.unique and ' unique' or ''), 'QuerentDim' } }
  end)
  group('checks', relation.checks or {}, function(check)
    return child('check', check.name or check.expression),
      { { check.expression }, { check.name and ' ' .. check.name or '', 'QuerentDim' } }
  end)
  group('triggers', relation.triggers or {}, function(trigger)
    return child('trigger', trigger.name), { { trigger.name }, { ' ' .. trigger.action, 'QuerentDim' } }
  end)
end

--- The groups of a schema: tables, views, functions and the rest.
local function add_schema(depth, parent, schema)
  local function group(title, list, show)
    if #list == 0 then
      return
    end
    local label = title == 'tables' and has_keys(parent.connection) and 'groups of keys' or title
    local node = {
      path = parent.path .. '\0' .. title,
      connection = parent.connection,
      schema = schema.name,
      kind = 'group',
      name = title,
      opens = true,
    }
    -- Tables are what most people look for.
    if title == 'tables' and open[node.path] == nil then
      open[node.path] = true
    end
    add(depth, node, { { label }, { ' ' .. util.count(#list), 'QuerentDim' } })
    if open[node.path] then
      for _, item in ipairs(list) do
        show(node, item)
      end
    end
  end
  local function child(group_node, kind, name, more)
    return vim.tbl_extend('force', {
      path = ('%s\0%s'):format(group_node.path, name),
      connection = parent.connection,
      schema = schema.name,
      kind = kind,
      name = name,
    }, more or {})
  end
  for _, entry in ipairs(GROUPS) do
    local list = {}
    for _, relation in ipairs(schema.relations or {}) do
      if entry[2][relation.kind] then
        table.insert(list, relation)
      end
    end
    group(entry[1], list, function(group_node, relation)
      local node = child(group_node, 'relation', relation.name, { opens = true })
      local detail = (relation.rowEstimate or 0) > 0 and ' ~' .. util.count(relation.rowEstimate) or ''
      if relation.kind == 'materializedView' then
        detail = detail .. ' materialized'
      elseif relation.kind == 'foreignTable' then
        detail = detail .. ' foreign'
      elseif relation.kind == 'partitionedTable' then
        detail = detail .. ' partitioned'
      end
      add(depth + 1, node, { { relation.name }, { detail, 'QuerentDim' } })
      if open[node.path] then
        add_relation(depth + 2, node)
      end
    end)
  end
  group('functions', schema.routines or {}, function(group_node, routine)
    local text = arguments(routine)
    local node = child(group_node, 'routine', routine.name, {
      path = ('%s\0%s\0%s'):format(group_node.path, routine.name, routine.signature or text),
      signature = routine.signature,
    })
    local returns = routine.returns and ' → ' .. routine.returns or ''
    add(depth + 1, node, { { routine.name }, { text .. returns, 'QuerentDim' } })
  end)
  group('types', schema.types or {}, function(group_node, type)
    local detail = type.values and ('enum (%s)'):format(table.concat(type.values, ', '))
      or type.base and ('%s of %s'):format(type.kind, type.base)
      or type.kind
    add(depth + 1, child(group_node, 'type', type.name), { { type.name }, { ' ' .. detail, 'QuerentDim' } })
  end)
  group('sequences', schema.sequences or {}, function(group_node, sequence)
    local owner = sequence.ownedBy and (' of %s.%s'):format(sequence.ownedBy[1], sequence.ownedBy[2]) or ''
    add(depth + 1, child(group_node, 'sequence', sequence.name), { { sequence.name }, { owner, 'QuerentDim' } })
  end)
end

--- The consoles of a connection, when there is more than the first one.
local function add_consoles(name, path)
  local others = consoles.others(name)
  if #others == 0 then
    return
  end
  local group = {
    path = path .. '\0\0consoles',
    connection = name,
    kind = 'group',
    name = 'consoles',
    opens = true,
  }
  if open[group.path] == nil then
    open[group.path] = true
  end
  add(1, group, { { 'consoles' }, { ' ' .. #others + 1, 'QuerentDim' } })
  if open[group.path] then
    -- The first one has no name.
    for index = 0, #others do
      add(2, {
        path = group.path .. '\0' .. (others[index] or ''),
        connection = name,
        kind = 'console',
        console = others[index],
      }, { { others[index] or 'console' } })
    end
  end
end

local function add_connection(connection)
  local node = {
    path = connection.name,
    connection = connection.name,
    kind = 'connection',
    name = connection.name,
    opens = not connection.problem,
    problem = connection.problem,
  }
  local parts = { { connection.name .. ' ', 'QuerentTitle' } }
  vim.list_extend(parts, connections.marks(connection))
  add(0, node, parts)
  if connection.problem then
    -- The name says already which file it is.
    note(1, node, (connection.problem:gsub('^`[^`]*`: ', '')), 'QuerentError')
  end
  if not open[node.path] or connection.problem then
    return
  end
  add_consoles(connection.name, node.path)
  local known = database(connection.name)
  local outline = known.outline
  if known.problem then
    note(1, node, known.problem, 'QuerentError')
  elseif not outline then
    note(1, node, 'loading ...', 'QuerentDim')
  end
  if not outline then
    return
  end
  if #(outline.missing or {}) > 0 then
    note(1, node, ('This login may not see all %s.'):format(table.concat(outline.missing, ', ')), 'QuerentWarning')
  end
  local system = {}
  for _, schema in ipairs(outline.schemas) do
    if schema.system then
      table.insert(system, schema)
    else
      local its = {
        path = node.path .. '\0' .. schema.name,
        connection = connection.name,
        schema = schema.name,
        kind = 'schema',
        name = schema.name,
        opens = true,
      }
      add(1, its, { { schema.name } })
      if open[its.path] then
        local is_empty = true
        for _, list in ipairs({ 'relations', 'routines', 'types', 'sequences' }) do
          is_empty = is_empty and #(schema[list] or {}) == 0
        end
        if is_empty then
          note(2, its, 'empty', 'QuerentDim')
        end
        add_schema(2, its, schema)
      end
    end
  end
  if #system > 0 then
    local group = {
      path = node.path .. '\0\0system',
      connection = connection.name,
      kind = 'group',
      name = 'system schemas',
      opens = true,
    }
    add(1, group, { { 'system schemas', 'QuerentDim' } })
    if open[group.path] then
      for _, schema in ipairs(system) do
        local its = {
          path = group.path .. '\0' .. schema.name,
          connection = connection.name,
          schema = schema.name,
          kind = 'schema',
          name = schema.name,
          system = true,
          opens = true,
        }
        add(2, its, { { schema.name } })
        if open[its.path] then
          local content = known.system[schema.name]
          if content and content.schema then
            add_schema(3, its, content.schema)
          else
            note(3, its, content and content.problem or 'loading ...', content and content.problem and 'QuerentError' or 'QuerentDim')
          end
        end
      end
    end
  end
end

local function add_hints()
  if not config.options.hints then
    return
  end
  local hints = {}
  for _, hint in ipairs({
    { 'open', 'open' },
    { 'console', 'write SQL' },
    { 'rows', 'rows' },
    { 'use', 'use here' },
    { 'search', 'find' },
    { 'add', 'add' },
  }) do
    local key = keys.first('sidebar', hint[1])
    if key then
      table.insert(hints, { key, hint[2], hint[1] })
    end
  end
  table.insert(hints, { 'Ctrl-W l', 'right' })
  local width = M.window() and vim.api.nvim_win_get_width(M.window()) or 34
  local text, list, places = ' ', {}, {}
  local function flush()
    table.insert(nodes, { path = '\0hint' .. #nodes, kind = 'hint', text = text, places = places })
    marks[#nodes] = list
    text, list, places = ' ', {}, {}
  end
  for _, hint in ipairs(hints) do
    local piece = hint[1] .. ' ' .. hint[2]
    if #text + #piece + 1 > width and text ~= ' ' then
      flush()
    end
    table.insert(places, { #text, #text + #piece, hint[3] })
    table.insert(list, { #text, #text + #hint[1], 'QuerentKey' })
    table.insert(list, { #text + #hint[1], #text + #piece, 'QuerentDim' })
    text = text .. piece .. '  '
  end
  if text ~= ' ' then
    flush()
  end
  table.insert(nodes, { path = '\0space', kind = 'hint', text = '' })
end

local function build()
  nodes, marks = {}, {}
  add_hints()
  -- Without any connection, there is something else to do first.
  local has_none = connections.list ~= nil and #connections.list == 0
  for index, offer in ipairs(has_none and {} or offers) do
    local key = keys.first('sidebar', 'open') or 'Enter'
    note(0, { path = '\0offer' .. index, kind = 'offer', offer = offer }, ('%s reopens %s'):format(key, offer.text), 'QuerentTitle')
  end
  if #offers > 0 and not has_none then
    table.insert(nodes, { path = '\0below', kind = 'hint', text = '' })
  end
  local list = connections.list
  if connections.problem then
    note(0, { path = '\0problem', kind = 'problem' }, connections.problem, 'QuerentError')
  end
  if not list then
    if not connections.problem then
      note(0, { path = '\0loading', kind = 'hint' }, 'loading ...', 'QuerentDim')
    end
    return
  end
  if connections.locked and #list > 0 then
    local key = keys.first('sidebar', 'open') or ':Querent unlock'
    note(0, { path = '\0locked', kind = 'locked' }, ('The SSH key is locked. %s here opens it.'):format(key), 'QuerentWarning')
  end
  if #list == 0 then
    local key = keys.first('sidebar', 'add') or ':Querent add'
    note(0, { path = '\0empty', kind = 'empty' }, ('No connections yet. %s adds the first one.'):format(key), 'QuerentWarning')
  end
  for _, connection in ipairs(list) do
    add_connection(connection)
  end
end

--- The window with the list in this tab page.
function M.window()
  -- Somebody can have split it, and a key belongs to the window with the cursor.
  local here = vim.api.nvim_get_current_win()
  if buffer and vim.api.nvim_win_get_buf(here) == buffer then
    return here
  end
  for _, window in ipairs(vim.api.nvim_tabpage_list_wins(0)) do
    -- For a moment there can be a file in it, see `buffers.lua`.
    if util.role(window) == 'sidebar' and vim.api.nvim_win_get_buf(window) == buffer then
      return window
    end
  end
end

--- Whether the list has its buffer. `:bdelete` leaves one without the keys, so then it needs another.
local function is_there()
  return buffer ~= nil and vim.api.nvim_buf_is_loaded(buffer)
end

--- Draws everything again. The cursor stays on its node, also when that has moved.
function M.draw()
  if not is_there() then
    return
  end
  local cursors = {}
  for _, window in ipairs(vim.fn.win_findbuf(buffer)) do
    local cursor = vim.api.nvim_win_get_cursor(window)
    cursors[window] = { node = nodes[cursor[1]], column = cursor[2] }
  end
  build()
  local lines = {}
  for index, node in ipairs(nodes) do
    -- A name can have a line break.
    lines[index] = util.one_line(node.text)
  end
  util.set_lines(buffer, 0, -1, lines)
  for window, cursor in pairs(cursors) do
    local wanted = cursor.node and cursor.node.path
    for index, node in ipairs(nodes) do
      if node.path == wanted then
        vim.api.nvim_win_set_cursor(window, { index, cursor.column })
        break
      end
    end
  end
end

vim.api.nvim_set_decoration_provider(decorations, {
  on_win = function(_, _, other)
    return other == buffer
  end,
  on_line = function(_, _, _, row)
    for _, part in ipairs(marks[row + 1] or {}) do
      vim.api.nvim_buf_set_extmark(buffer, decorations, row, part[1], {
        end_col = part[2],
        hl_group = part[3],
        ephemeral = true,
        strict = false,
      })
    end
  end,
})

-- Loading

--- Asks for the names in a database. What was there before stays on the screen meanwhile. Has to
--- be called with `async.go`.
local function load(name, refresh, quiet)
  local known = database(name)
  if known.loading and not refresh then
    return
  end
  known.loading = (known.loading or 0) + 1
  local mine = known.loading
  local answer, err =
    client.request('querent/outline', { connection = name, refresh = refresh or false }, { quiet = quiet })
  if known.loading ~= mine then
    return
  end
  known.loading = nil
  if answer then
    known.outline, known.problem = answer, nil
    known.relations, known.system = {}, {}
    local own = vim.tbl_filter(function(schema)
      return not schema.system
    end, answer.schemas)
    for _, schema in ipairs(own) do
      local path = name .. '\0' .. schema.name
      local is_default = vim.list_contains(answer.defaultSchemas, schema.name)
      if open[path] == nil and (#own == 1 or is_default) then
        open[path] = true
      end
    end
  else
    known.problem = client.describe(err)
  end
  M.draw()
  M.load_open(name)
end

local function load_relation(node)
  local known = database(node.connection)
  local key = node.schema .. '\0' .. node.name
  if known.relations[key] then
    return
  end
  local entry = {}
  known.relations[key] = entry
  async.go(function()
    local answer, err = client.request('querent/relation', {
      connection = node.connection,
      schema = node.schema,
      name = node.name,
    })
    if answer then
      entry.relation, entry.select = answer.relation, answer.select
    else
      entry.problem = client.describe(err)
    end
    M.draw()
  end)
end

local function load_system(node)
  local known = database(node.connection)
  if known.system[node.schema] then
    return
  end
  local entry = {}
  known.system[node.schema] = entry
  async.go(function()
    local answer, err =
      client.request('querent/outline', { connection = node.connection, schema = node.schema })
    entry.schema = answer and answer.schemas[1]
    entry.problem = err and client.describe(err) or not entry.schema and 'It is gone.' or nil
    M.draw()
  end)
end

--- Loads what is inside of a node that has just been opened.
local function load_node(node)
  if node.kind == 'connection' then
    if not database(node.name).outline then
      database(node.name).problem = nil
      async.go(load, node.name)
    end
  elseif node.kind == 'relation' then
    load_relation(node)
  elseif node.system then
    load_system(node)
  end
end

--- Loads the details again that are open in a database.
function M.load_open(name)
  for _, node in ipairs(vim.list_extend({}, nodes)) do
    if node.connection == name and open[node.path] and (node.kind == 'relation' or node.system) then
      load_node(node)
    end
  end
end

-- What the keys do

local function node_under_cursor()
  local window = M.window()
  return window and nodes[vim.api.nvim_win_get_cursor(window)[1]]
end

--- The connection of the line under the cursor. Says so if there is none.
local function connection_under_cursor()
  local node = node_under_cursor()
  if node and node.connection then
    return node.connection
  elseif connections.list and #connections.list == 0 then
    util.say(
      ('there is no connection yet. %s adds one'):format(keys.first('sidebar', 'add') or '`:Querent add`')
    )
    return nil
  end
  util.say('go to a connection first')
end

local OBJECTS = { relation = true, routine = true, type = true, sequence = true, index = true, trigger = true }

local function definition()
  local node = node_under_cursor()
  local kind, name = node and node.kind, node and node.name
  if node and not OBJECTS[kind] and node.relation then
    kind, name = 'relation', node.relation
  end
  if not OBJECTS[kind] then
    util.say('go to a table, view, function or another object first')
    return
  end
  async.go(function()
    local answer, err = client.request('querent/definition', {
      connection = node.connection,
      object = {
        kind = kind,
        schema = node.schema,
        name = name,
        relation = (kind == 'index' or kind == 'trigger') and node.relation or nil,
        signature = kind == 'routine' and node.signature or nil,
      },
    })
    if not answer then
      util.warn(client.describe(err))
      return
    end
    require('querent.float').show({
      title = ('%s.%s'):format(node.schema, name),
      lines = vim.split(vim.trim(answer.sql), '\n'),
      syntax = 'sql',
      footer = 'q closes, y copies a selection',
    })
  end)
end

--- Adds a connection and goes to it, so that Enter opens it.
local function add_connection_here()
  local name = connections.add()
  local window = M.window()
  for index, node in ipairs(nodes) do
    if name and window and node.kind == 'connection' and node.name == name then
      vim.api.nvim_win_set_cursor(window, { index, 0 })
    end
  end
end

local function toggle()
  local node = node_under_cursor()
  if not node then
    return
  end
  if node.kind == 'offer' then
    offers = {}
    M.draw()
    reopen.open(node.offer)
  elseif node.kind == 'locked' then
    async.go(connections.unlock)
  elseif node.kind == 'empty' then
    async.go(add_connection_here)
  elseif node.kind == 'problem' then
    async.go(connections.load)
  elseif node.opens then
    open[node.path] = not open[node.path]
    if open[node.path] then
      load_node(node)
    end
    M.draw()
  elseif node.kind == 'console' then
    consoles.open(node.connection, node.console)
  elseif OBJECTS[node.kind] then
    definition()
  end
end

--- Opens what is under the cursor, or goes into it.
local function expand()
  local node = node_under_cursor()
  if node and node.opens and not open[node.path] then
    toggle()
  elseif node and node.opens then
    vim.cmd.normal({ 'j', bang = true })
  end
end

--- Closes what is under the cursor, or goes to what it is in.
local function collapse()
  local window = M.window()
  local node = node_under_cursor()
  if node and node.opens and open[node.path] then
    toggle()
  elseif node and node.depth then
    for index = vim.api.nvim_win_get_cursor(window)[1] - 1, 1, -1 do
      local above = nodes[index]
      if above.depth and above.depth < node.depth and not above.note then
        vim.api.nvim_win_set_cursor(window, { index, 0 })
        return
      end
    end
  end
end

local function console()
  local name = connection_under_cursor()
  if name then
    require('querent.consoles').open(name)
  end
end

local function use()
  local name = connection_under_cursor()
  if name then
    local window = util.main_window()
    vim.api.nvim_set_current_win(window)
    require('querent.buffers').connect(vim.api.nvim_win_get_buf(window), name)
  end
end

--- One session for each connection that shows first rows. The sessions of buffers can have a
--- transaction open, in which nobody expects another statement.
local readers = {}

local function rows()
  local node = node_under_cursor()
  local relation = node and (node.kind == 'relation' and node.name or node.relation)
  if not relation then
    util.say('go to a table or view first')
    return
  end
  async.go(function()
    local answer, err = client.request('querent/relation', {
      connection = node.connection,
      schema = node.schema,
      name = relation,
    })
    if not answer then
      util.warn(client.describe(err))
      return
    end
    local name = node.connection
    if not readers[name] or readers[name].closed then
      readers[name] = sessions.new(name, 'the list of connections')
    end
    require('querent.run').run(readers[name], { text = answer.select })
  end)
end

local function refresh()
  local node = node_under_cursor()
  async.go(function()
    connections.load()
    if node and node.connection and open[node.connection] then
      load(node.connection, true)
      util.say(('%s is up to date'):format(node.connection))
    end
  end)
end

--- Opens everything above an object and goes there. Returns its node, or nothing if it isn't there.
local function reveal(name, schema, group, object, system)
  local base = system and name .. '\0\0system\0' .. schema or name .. '\0' .. schema
  if system then
    open[name .. '\0\0system'] = true
  end
  open[name] = true
  open[base] = true
  open[base .. '\0' .. group] = true
  M.show()
  M.draw()
  local wanted = ('%s\0%s\0%s'):format(base, group, object)
  for index, node in ipairs(nodes) do
    if node.path == wanted then
      vim.api.nvim_win_set_cursor(M.window(), { index, 0 })
      return node
    end
  end
end

--- The names in a database, which are read first if nobody has. Returns nothing after an error, and
--- has said so then. Has to be called with `async.go`.
local function outline_of(name)
  if not connections.list then
    connections.load()
  end
  local known = database(name)
  if not known.outline then
    load(name)
    -- Somebody else may be loading it already.
    while known.loading do
      async.sleep(30)
    end
    if not known.outline then
      util.warn(known.problem or 'the database did not answer')
    end
  end
  return known.outline
end

--- Whether something is a view, also one that keeps its rows.
local function is_view(relation)
  return relation.kind == 'view' or relation.kind == 'materializedView'
end

--- Where somebody was typing who has come here with a key. `hide` leads back there.
local way_back

--- Goes to a table or view and opens it. `place` is from `typing.remember`, for the way back.
function M.show_table(name, schema, relation, place)
  place = place and place.was_typing and place or nil
  local function stay()
    if place then
      typing.back(place)
    end
  end
  --- Its node, if it is in the list.
  local function go()
    for _, its in ipairs(database(name).outline.schemas) do
      if its.name == schema then
        local content = its
        if its.system then
          -- Those of the database itself have come empty.
          load_system({ connection = name, schema = schema })
          local entry = database(name).system[schema]
          for _ = 1, 100 do
            if entry.schema or entry.problem then
              break
            end
            async.sleep(30)
          end
          content = entry.schema or {}
        end
        for _, one in ipairs(content.relations or {}) do
          if one.name == relation then
            return reveal(name, schema, is_view(one) and 'views' or 'tables', relation, its.system)
          end
        end
      end
    end
  end
  async.go(function()
    if not outline_of(name) then
      stay()
      return
    end
    local node = go()
    if not node then
      -- It is newer than the list.
      load(name)
      node = go()
    end
    if not node then
      util.say(('%s.%s isn\'t in the list of connections'):format(schema, relation))
      stay()
      return
    end
    way_back = place
    open[node.path] = true
    load_node(node)
    M.draw()
  end)
end

--- Lets the user find an object of a connection by its name.
function M.find(name)
  if not name then
    local node = node_under_cursor()
    name = node and node.connection
  end
  async.go(function()
    name = name or connections.pick('Find something in')
    if not name then
      return
    end
    local outline = outline_of(name)
    if not outline then
      return
    end
    local own = 0
    for _, schema in ipairs(outline.schemas) do
      own = own + (schema.system and 0 or 1)
    end
    local items = {}
    for _, schema in ipairs(outline.schemas) do
      local function offer(group, kind, object, tail)
        local path = group == 'functions' and object .. '\0' .. tail or object
        local prefix = own > 1 and schema.name .. '.' or ''
        table.insert(items, {
          text = object .. ' ' .. schema.name,
          parts = { { prefix, 'QuerentDim' }, { object }, { '  ' .. kind, 'QuerentDim' } },
          go = function()
            reveal(name, schema.name, group, path)
          end,
        })
      end
      for _, relation in ipairs(schema.relations or {}) do
        offer(
          is_view(relation) and 'views' or 'tables',
          is_view(relation) and 'view' or has_keys(name) and 'keys' or 'table',
          relation.name
        )
      end
      for _, routine in ipairs(schema.routines or {}) do
        offer('functions', 'function', routine.name, routine.signature or arguments(routine))
      end
      for _, type in ipairs(schema.types or {}) do
        offer('types', 'type', type.name)
      end
      for _, sequence in ipairs(schema.sequences or {}) do
        offer('sequences', 'sequence', sequence.name)
      end
    end
    picker.pick({ title = 'Find in ' .. name, items = items, empty = 'There is nothing in here.' }, function(item)
      if item then
        item.go()
      end
    end)
  end)
end

local function with_connection(work)
  return function()
    local name = connection_under_cursor()
    if name then
      async.go(work, name)
    end
  end
end

--- Does something with a console if the cursor is on one that has a name.
local function on_console(work, otherwise)
  return function()
    local node = node_under_cursor()
    if not node or node.kind ~= 'console' then
      otherwise()
    elseif node.console then
      async.go(work, node.connection, node.console)
    else
      util.say('the first console belongs to the connection and has its name')
    end
  end
end

--- Where the cursor was before it went to a hint.
local last_line
--- Where it was when the window closed.
local last_path

local function set_up()
  buffer = util.scratch('querent://connections', 'querent-sidebar')
  -- Neovim would look for a manual. Above SQL, `K` shows how a table is built.
  vim.keymap.set('n', 'K', function()
    local parts = {}
    for _, its in ipairs({ { 'open', 'opens this' }, { 'definition', 'shows its SQL' }, { 'help', 'shows all keys' } }) do
      local key = keys.first('sidebar', its[1])
      table.insert(parts, key and key .. ' ' .. its[2])
    end
    util.say('here ' .. table.concat(parts, ', '))
  end, { buffer = buffer, nowait = true, desc = 'Querent: What to press instead' })
  keys.map(buffer, 'sidebar', {
    open = toggle,
    expand = expand,
    collapse = collapse,
    console = console,
    new_console = function()
      local name = connection_under_cursor()
      if name then
        require('querent.consoles').choose(name)
      end
    end,
    history = function()
      -- On a line that belongs to no connection: of all.
      local node = node_under_cursor()
      require('querent.history').show(node and node.connection)
    end,
    use = use,
    rows = rows,
    definition = definition,
    search = function()
      M.find()
    end,
    refresh = refresh,
    add = function()
      async.go(add_connection_here)
    end,
    edit = with_connection(connections.edit),
    rename = on_console(consoles.rename_one, with_connection(connections.rename)),
    test = with_connection(connections.test),
    remove = on_console(consoles.remove, with_connection(connections.remove)),
    hide = M.hide,
    help = function()
      keys.help('sidebar')
    end,
  }, false, {
    g = function()
      local key = keys.first('sidebar', 'help')
      return key and key .. ' shows all keys' or 'nothing begins with this key here'
    end,
  })
  local actions = {
    open = toggle,
    console = console,
    use = use,
    rows = rows,
    search = function()
      M.find()
    end,
    add = function()
      async.go(add_connection_here)
    end,
  }
  --- The node under the mouse, and the column there.
  local function clicked()
    local mouse = vim.fn.getmousepos()
    local node = mouse.winid == M.window() and nodes[mouse.line]
    return node or nil, mouse.column - 1, mouse
  end
  -- A click on the arrow, as in other programs, or on a hint.
  vim.keymap.set('n', '<LeftRelease>', function()
    local node, column, mouse = clicked()
    if not node then
      return
    end
    for _, place in ipairs(node.places or {}) do
      if column >= place[1] and column < place[2] and actions[place[3]] then
        -- The hint is about the line where the cursor was before the click.
        if last_line and nodes[last_line] then
          vim.api.nvim_win_set_cursor(mouse.winid, { last_line, 0 })
        end
        actions[place[3]]()
        return
      end
    end
    if node.opens and column >= node.arrow and column <= node.arrow + 3 then
      vim.api.nvim_win_set_cursor(mouse.winid, { mouse.line, 0 })
      toggle()
    end
  end, { buffer = buffer, desc = 'Querent: Open or close with a click on the arrow' })
  vim.keymap.set({ 'n', 'x' }, '<RightMouse>', '<LeftMouse>', { buffer = buffer, desc = 'Go there' })
  vim.keymap.set('n', '<2-LeftMouse>', '<LeftMouse>', { buffer = buffer, desc = 'Go there' })
  vim.keymap.set('n', '<2-LeftRelease>', function()
    local node, column = clicked()
    if not node or node.places or (node.opens and column <= node.arrow + 3) then
      return
    elseif node.kind == 'relation' then
      rows()
    else
      toggle()
    end
  end, { buffer = buffer, desc = 'Querent: Show the rows of a table, or open what is there' })
  vim.api.nvim_create_autocmd('WinLeave', {
    buffer = buffer,
    callback = function()
      -- Somebody has gone on by themselves.
      way_back = nil
    end,
  })
  vim.api.nvim_create_autocmd('CursorMoved', {
    buffer = buffer,
    callback = function()
      local line = vim.api.nvim_win_get_cursor(0)[1]
      if nodes[line] and nodes[line].kind ~= 'hint' then
        last_line = line
      end
    end,
  })
end

--- Where people begin: at the first connection, or at what is in the way of having one.
local function go_to_first(window)
  for index, node in ipairs(nodes) do
    if last_path and node.path == last_path then
      vim.api.nvim_win_set_cursor(window, { index, 0 })
      return
    end
  end
  for index, node in ipairs(nodes) do
    if node.kind ~= 'hint' then
      vim.api.nvim_win_set_cursor(window, { index, 0 })
      break
    end
  end
end

--- The settings of the window.
local function dress(window)
  util.plain_window(window, {
    winbar = '%{%v:lua.require\'querent.bar\'.sidebar()%}',
    winfixwidth = true,
    -- Dots where a line goes on behind the edge.
    list = true,
    listchars = 'extends:…,precedes:…',
  })
end

--- Puts the list back into the window, after a file has got into it.
function M.restore(window)
  if not is_there() then
    set_up()
  end
  vim.api.nvim_win_set_buf(window, buffer)
  dress(window)
  M.draw()
end

-- Whether the cursor still has to go to the first connection, once it is known.
local first = true

--- Opens the window, or goes there.
function M.show()
  local window = M.window()
  if window then
    vim.api.nvim_set_current_win(window)
    return
  end
  if not is_there() then
    set_up()
  end
  local width = math.max(28, math.min(44, math.floor(vim.o.columns * 0.3)))
  window = vim.api.nvim_open_win(buffer, true, { split = 'left', win = -1, width = width })
  vim.w[window].querent = 'sidebar'
  dress(window)
  offers = reopen.offers()
  M.draw()
  go_to_first(window)
  -- They are read again, and by then somebody can have gone to the hints above.
  first = first and not connections.list
  async.go(connections.load)
end

function M.hide()
  local window = M.window()
  if window then
    local node = nodes[vim.api.nvim_win_get_cursor(window)[1]]
    last_path = node and node.kind ~= 'hint' and node.path or last_path
    if #vim.api.nvim_tabpage_list_wins(0) == 1 then
      util.main_window()
    end
    local place = way_back
    vim.api.nvim_win_close(window, false)
    if place then
      typing.back(place)
    end
    util.swallow_q()
  end
end

function M.toggle()
  if M.window() then
    M.hide()
  else
    M.show()
  end
end

function M.refresh()
  if M.window() then
    refresh()
  else
    M.show()
  end
end

events.on('connections', function()
  M.draw()
  -- The first connection is where people begin, not the hints above.
  local window = M.window()
  if first and window and connections.list then
    first = false
    -- Unless somebody has gone somewhere already.
    if (nodes[vim.api.nvim_win_get_cursor(window)[1]] or { kind = 'hint' }).kind == 'hint' then
      go_to_first(window)
    end
  end
end)

events.on('consoles', function()
  M.draw()
end)

events.on('sessions', function()
  if #offers > 0 and #reopen.offers() == 0 then
    offers = {}
    M.draw()
  end
end)

events.on('catalog', function(name)
  if databases[name] and databases[name].outline then
    async.go(load, name, false, true)
  end
end)

table.insert(client.when_gone, function()
  for _, known in pairs(databases) do
    known.loading = nil
  end
end)

vim.api.nvim_create_autocmd('FocusGained', {
  group = vim.api.nvim_create_augroup('querent.sidebar', {}),
  callback = function()
    -- Somebody may have used `querent connection` in a terminal.
    if M.window() and client.is_running() then
      async.go(connections.load)
    end
  end,
})

--- The width changes how texts are wrapped.
vim.api.nvim_create_autocmd('WinResized', {
  group = 'querent.sidebar',
  callback = function()
    if vim.list_contains(vim.v.event.windows, M.window()) then
      M.draw()
    end
  end,
})

bar.redraw()

return M
