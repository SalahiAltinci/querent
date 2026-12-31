--- What has run in the files of this computer's Neovims, for each connection, and the list that
--- brings a statement back. Choosing one never runs it.
---
--- A statement that holds a password isn't written down. The engine says which one does.
local async = require('querent.async')
local client = require('querent.client')
local config = require('querent.config')
local connections = require('querent.connections')
local float = require('querent.float')
local memory = require('querent.memory')
local picker = require('querent.picker')
local util = require('querent.util')

local M = {}

--- For each connection.
local MOST = 1000
--- Of a longer statement, such as the inserts of a whole table, only the beginning is kept.
local LONGEST = 100000
local BEGINNING = 1000

local function log(connection)
  return 'history/' .. connection
end

--- Whether what runs on a connection is written down.
local function is_on(connection)
  local wish = memory.history()
  return config.options.history and not wish.all and not wish.off[connection]
end

--- Those that run now.
local running = {}

local warned = false

local function write(entry)
  local connection = entry.connection
  entry.connection = nil
  local problem = memory.append(log(connection), entry, MOST)
  if problem and not warned then
    warned = true
    util.warn('the history can\'t be written: ' .. problem)
  end
end

--- Notes that a statement begins. Returns what `M.finish` needs, or nothing when nobody writes it
--- down.
function M.begin(order, statement)
  if statement.secret or not is_on(order.connection) then
    return nil
  end
  local text = statement.text
  local now = vim.uv.clock_gettime('realtime')
  local entry = { at = now.sec + math.floor(now.nsec / 1000000) / 1000, connection = order.connection, sql = text }
  if #text > LONGEST then
    entry.sql = text:sub(1, BEGINNING + vim.str_utf_end(text, BEGINNING))
    entry.length = #text
  end
  running[entry] = true
  return entry
end

--- Writes it down with what has become of it.
function M.finish(entry, answer, err)
  running[entry] = nil
  if answer then
    entry.rows = answer.columns and answer.rowCount or nil
    entry.more = answer.columns and answer.truncated or nil
    entry.changed = not answer.columns and answer.affected or nil
  else
    local kind = type(err.data) == 'table' and err.data.kind
    if err.code == 'stopped' or err.code == client.OUTDATED or err.code == client.NEEDS_CONFIRMATION then
      -- It has never begun.
      return
    end
    entry.failed = err.is_unknown and 'unknown' or kind == 'cancelled' and 'cancelled' or 'failed'
  end
  write(entry)
end

vim.api.nvim_create_autocmd('VimLeavePre', {
  group = vim.api.nvim_create_augroup('querent.history', {}),
  callback = function()
    for entry in pairs(running) do
      entry.failed = 'unknown'
      write(entry)
    end
  end,
})

-- The list

local function outcome(entry)
  if entry.failed then
    return entry.failed, 'QuerentError'
  elseif entry.rows then
    return (entry.more and '%s+ rows' or entry.rows == 1 and '%s row' or '%s rows'):format(util.count(entry.rows))
  elseif entry.changed then
    return util.count(entry.changed) .. ' changed'
  end
  return 'done'
end

--- What is in the log of a connection, the newest first, and each statement only once.
local function entries_of(connection)
  local records = vim.tbl_filter(function(record)
    return type(record.at) == 'number' and type(record.sql) == 'string'
  end, memory.records(log(connection)))
  local list, seen = {}, {}
  for index = #records, math.max(1, #records - MOST + 1), -1 do
    local entry = records[index]
    if not seen[entry.sql] then
      seen[entry.sql] = true
      entry.connection, entry.order = connection, index
      table.insert(list, entry)
    end
  end
  return list
end

local function padded(text, width, at_right)
  local space = (' '):rep(width - util.width(text))
  return at_right and space .. text or text .. space
end

--- Puts the lines of the list together: time, connection, what became of it, and the statement.
local function items_of(entries)
  table.sort(entries, function(a, b)
    if a.at ~= b.at then
      return a.at > b.at
    end
    return a.order > b.order
  end)
  local now, items, widths = os.time(), {}, { 0, 0, 0 }
  for index, entry in ipairs(entries) do
    local what, group = outcome(entry)
    local item = {
      entry = entry,
      columns = { util.when(entry.at, now), entry.connection, what },
      group = group,
    }
    for column, text in ipairs(item.columns) do
      widths[column] = math.max(widths[column], util.width(text))
    end
    items[index] = item
  end
  local production = {}
  for _, item in ipairs(items) do
    local entry, name = item.entry, item.entry.connection
    if production[name] == nil then
      production[name] = connections.is_production(name)
    end
    item.text = name .. ' ' .. entry.sql
    -- Only for those on the screen. There can be thousands.
    item.parts = function()
      return {
        { padded(item.columns[1], widths[1]) .. ' ', 'QuerentDim' },
        { (' %s '):format(name), production[name] and 'QuerentProduction' or nil },
        { (' '):rep(widths[2] - util.width(name)) },
        { padded(item.columns[3], widths[3], true) .. '  ', item.group or 'QuerentDim' },
        { (entry.sql:sub(1, 400):gsub('%s+', ' ')) },
      }
    end
  end
  return items
end

--- Where a statement goes: behind the one at the cursor, or into the empty line there. Returns the
--- lines that it replaces, from 0, and where the statement before needs a semicolon. `statements`
--- are those of the buffer, or nothing when they aren't known.
local function gap(buffer, row, statements)
  local lines = vim.api.nvim_buf_get_lines(buffer, 0, -1, false)
  local function is_empty(at)
    return (lines[at + 1] or ''):find('^%s*$') ~= nil
  end
  local last = row
  local before
  for _, statement in ipairs(statements or {}) do
    local range = statement.range
    if range.start.line <= last then
      last = math.max(last, range['end'].line)
      before = range['end']
    end
  end
  local semicolon
  -- A block of Oracle ends with one of its own.
  if before and not (lines[before.line + 1] or ''):sub(1, before.character):find(';$') then
    local rest = (lines[before.line + 1] or ''):sub(before.character + 1)
    local behind = { rest }
    vim.list_extend(behind, lines, before.line + 2, before.line + 20)
    semicolon = not table.concat(behind, '\n'):find('^%s*;') and before or nil
  end
  if before and last == before.line and (lines[last + 2] or ''):find('^%s*/%s*$') then
    -- The slash that ends a block in Oracle belongs to it.
    last = last + 1
  end
  if last == row and is_empty(row) then
    return row, row + 1, semicolon, lines
  end
  return last + 1, last + 1, semicolon, lines
end

--- Puts a statement into a buffer, apart from what is there. Has to be called with `async.go`.
local function put(entry, window, buffer)
  local rules = connections.rules(entry.connection)
  local has_lines = rules and rules.kind == 'redis'
  local statements, tick
  for _ = 1, 3 do
    tick = vim.b[buffer].changedtick
    local text = table.concat(vim.api.nvim_buf_get_lines(buffer, 0, -1, false), '\n')
    local found = not has_lines
      and client.request('querent/statements', { connection = entry.connection, text = text }, { quiet = true })
    statements = found and found.statements
    if not vim.api.nvim_buf_is_valid(buffer) or not vim.api.nvim_win_is_valid(window) then
      return
    elseif tick == vim.b[buffer].changedtick then
      break
    end
  end
  if not vim.bo[buffer].modifiable then
    util.warn('this file can\'t be changed')
    return
  end
  vim.api.nvim_win_set_buf(window, buffer)
  vim.api.nvim_set_current_win(window)
  local first, last, semicolon, lines = gap(buffer, vim.api.nvim_win_get_cursor(window)[1] - 1, statements)
  local new = vim.split(entry.sql, '\r?\n')
  if not has_lines then
    if not new[#new]:find(';%s*$') then
      new[#new] = new[#new] .. ';'
    end
    if first > 0 and (lines[first] or ''):find('%S') then
      table.insert(new, 1, '')
    end
    if (lines[last + 1] or ''):find('%S') then
      table.insert(new, '')
    end
  end
  vim.api.nvim_buf_set_lines(buffer, first, last, false, new)
  if semicolon then
    vim.api.nvim_buf_set_text(buffer, semicolon.line, semicolon.character, semicolon.line, semicolon.character, { ';' })
  end
  vim.api.nvim_win_set_cursor(window, { first + 1 + (new[1] == '' and 1 or 0), 0 })
end

--- The window and the buffer that get a statement: the file here, if it has SQL, or the console of
--- the connection where it ran.
local function target(entry)
  local buffers = require('querent.buffers')
  local window = util.main_window()
  local buffer = vim.api.nvim_win_get_buf(window)
  if buffers.state[buffer] or vim.list_contains(buffers.FILETYPES, vim.bo[buffer].filetype) then
    return window, buffer
  end
  buffer = require('querent.consoles').open(entry.connection)
  window = vim.api.nvim_get_current_win()
  vim.api.nvim_win_set_cursor(window, { vim.api.nvim_buf_line_count(buffer), 0 })
  return window, buffer
end

--- Shows the list, of all connections or of one.
function M.show(connection)
  local wish = memory.history()
  local is_off = not config.options.history or wish.all or connection and wish.off[connection]
  local update = picker.pick({
    title = (connection and 'History of ' .. connection or 'History') .. (is_off and ' (off)' or ''),
    items = {},
    loading = 'loading ...',
    empty = is_off and 'The history is off. `:Querent history on` turns it on.'
      or 'Nothing yet. What runs in a file will be here.',
    footer = 'Type to search, Enter puts it into the file and runs nothing',
    preview = function(item)
      local entry = item.entry
      return entry.length
          and ('%s\n\n-- Only this beginning was kept. The statement had %s characters.'):format(
            entry.sql,
            util.count(entry.length)
          )
        or entry.sql
    end,
  }, function(item)
    if not item then
      return
    elseif item.entry.length then
      util.warn('only the beginning of this statement was kept, because it was so long')
      return
    end
    async.go(put, item.entry, target(item.entry))
  end)
  async.go(function()
    local all = {}
    for _, name in ipairs(connection and { connection } or memory.logs('history')) do
      vim.list_extend(all, entries_of(name))
      -- Keys go on working while many are read.
      async.sleep(0)
    end
    update(items_of(all))
  end)
end

-- Turning it off, and emptying it

local QUESTIONS = {
  off = 'Write no history for',
  on = 'Write the history for',
  clear = 'Empty the history of',
}

--- `what` is `off`, `on` or `clear`. Asks which connection when there is no name. Has to be called
--- with `async.go`.
function M.change(what, name)
  local all = not name
  if all then
    if not connections.list then
      connections.load()
    end
    local names = {}
    for _, connection in ipairs(connections.list or {}) do
      names[connection.name] = true
    end
    if what == 'clear' then
      -- Also those that are gone.
      for _, log_name in ipairs(memory.logs('history')) do
        names[log_name] = true
      end
    end
    local sorted = vim.tbl_keys(names)
    table.sort(sorted)
    local items = { { text = 'all connections', parts = { { 'all connections' } }, is_all = true } }
    for _, its in ipairs(sorted) do
      local note = what ~= 'clear' and (is_on(its) and '  on' or '  off') or ''
      table.insert(items, { text = its, parts = { { its }, { note, 'QuerentDim' } }, name = its })
    end
    local item = async.wait(function(done)
      picker.pick({ title = QUESTIONS[what], items = items, empty = '' }, done)
    end)
    if not item then
      return
    end
    all, name = item.is_all, item.name
  end
  local of = all and 'all connections' or name
  if what == 'clear' then
    local sure = async.wait(function(done)
      float.ask({
        title = 'Empty the history',
        lines = { ('This deletes the history of %s for good.'):format(of) },
        choices = { { key = 'y', text = 'Yes, delete it', value = true } },
        no = 'Keep it',
      }, done)
    end)
    if sure then
      for _, its in ipairs(all and memory.logs('history') or { name }) do
        memory.delete_log(log(its))
      end
      util.say(('the history of %s is empty'):format(of))
    end
    return
  end
  memory.set_history(function(wish)
    if all then
      wish.all = what == 'off' or nil
      wish.off = {}
    else
      wish.off[name] = what == 'off' or nil
    end
  end)
  if what == 'on' and not is_on(name or '') then
    util.warn(
      not config.options.history and 'the option `history` in your configuration turns it off'
        or 'it is still off for all connections. `:Querent history on` and `all connections` turns it on'
    )
  elseif what == 'on' then
    util.say(('what runs on %s is written down from now on'):format(of))
  else
    util.say(('nothing more is written down for %s. `:Querent history clear` deletes what is there'):format(of))
  end
end

--- After a connection got another name.
function M.rename(old, new)
  memory.rename_log(log(old), log(new))
  if memory.history().off[old] then
    memory.set_history(function(wish)
      wish.off[old], wish.off[new] = nil, true
    end)
  end
end

return M
