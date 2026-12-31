--- Runs statements of a buffer, one after the other, and shows in the text what became of them.
local client = require('querent.client')
local connections = require('querent.connections')
local events = require('querent.events')
local float = require('querent.float')
local async = require('querent.async')
local results = require('querent.results')
local util = require('querent.util')

local execute = require('querent.session').take_execute()

local M = {}

local marks = vim.api.nvim_create_namespace('querent.run')
--- Of its own, so that the marks of the language server stay.
local problems = vim.api.nvim_create_namespace('querent.problems')
util.show_problems(problems)

local function may_write(class)
  return class ~= 'read' and class ~= 'transaction'
end

--- Takes away what earlier statements have left in the text.
function M.clear(buffer)
  vim.api.nvim_buf_clear_namespace(buffer, marks, 0, -1)
  vim.diagnostic.reset(problems, buffer)
end

--- Asks before something may change a production database. Shows all of the statements.
local function agree(connection, statements)
  local lines = {
    #statements == 1 and 'This statement may change the production database:'
      or ('These %d statements may change the production database:'):format(#statements),
    '',
  }
  for _, statement in ipairs(statements) do
    for _, line in ipairs(vim.split(statement.text, '\n')) do
      table.insert(lines, '  ' .. line)
    end
    table.insert(lines, '')
  end
  lines[#lines] = nil
  return async.wait(function(done)
    float.ask({
      title = 'PRODUCTION: ' .. connection,
      lines = lines,
      marks = { { { 0, #lines[1], 'QuerentWarning' } } },
      choices = { { key = 'y', text = 'Yes, run it on ' .. connection, value = true } },
      no = 'No, don\'t run it',
      danger = true,
    }, done)
  end)
end

--- Where a position in the statement is in the buffer: line and byte, from 0. `position` counts
--- characters from 0.
local function place(statement, position)
  local before = vim.fn.strcharpart(statement.text, 0, position)
  local _, breaks = before:gsub('\n', '')
  local start = statement.range.start
  if breaks == 0 then
    return start.line, start.character + #before
  end
  return start.line + breaks, #before:match('[^\n]*$')
end

--- Marks the lines of a statement while it runs, and says at its end what became of it.
local function mark(buffer, statement, text, group)
  if not (buffer and vim.api.nvim_buf_is_valid(buffer)) then
    return
  end
  local range = statement.range
  local last = vim.api.nvim_buf_line_count(buffer) - 1
  local options = {
    id = statement.mark,
    end_row = math.min(range['end'].line, last),
    end_col = range['end'].line <= last and range['end'].character or 0,
    strict = false,
  }
  if not text then
    options.hl_group = 'QuerentRunning'
    options.priority = 300
  end
  local line = math.min(range.start.line, last)
  statement.mark = vim.api.nvim_buf_set_extmark(buffer, marks, line, range.start.character, options)
  if text then
    -- Its own mark, because this belongs behind the last line.
    statement.outcome = vim.api.nvim_buf_set_extmark(buffer, marks, options.end_row, 0, {
      id = statement.outcome,
      virt_text = { { '  ' .. text, group } },
      virt_text_pos = 'eol',
      hl_mode = 'combine',
    })
  end
end

--- How long the highlight stays at least, so that one sees it.
local SHORTEST = 150

local function outcome(answer)
  local parts = {}
  if answer.columns then
    table.insert(parts, (answer.truncated and 'first ' or '') .. util.many(answer.rowCount, 'row'))
  elseif answer.affected then
    table.insert(parts, util.many(answer.affected, 'row') .. ' changed')
  else
    table.insert(parts, 'done')
  end
  table.insert(parts, util.duration(answer.elapsedMs))
  return table.concat(parts, ', ')
end

--- Runs statements in a session, up to the first error. Each has a `text`, a `class` and, if it
--- comes from a buffer, a `range` there. Has to be called with `async.go`.
---
--- - `buffer`: where they are
--- - `max_rows`: instead of the usual limit
---
--- Returns whether all of them worked.
function M.run(session, statements, options)
  options = options or {}
  local buffer = options.buffer
  if session.running then
    util.warn(
      'the statement before is still running. `:Querent cancel` cancels it'
    )
    return false
  end
  if #statements == 0 then
    util.say('there is no statement here')
    return false
  end
  local agreed = {}
  if connections.is_production(session.connection) then
    local writes = vim.tbl_filter(function(statement)
      return may_write(statement.class)
    end, statements)
    if #writes > 0 then
      if not agree(session.connection, writes) then
        util.say('nothing was run')
        return false
      end
      for _, statement in ipairs(writes) do
        agreed[statement] = true
      end
    end
  end
  if buffer then
    M.clear(buffer)
  end
  local shown, totals, schema_changed = nil, { affected = 0, elapsed = 0 }, false
  for number, statement in ipairs(statements) do
    local began = vim.uv.hrtime()
    if buffer then
      mark(buffer, statement)
    end
    local answer, err = execute(session, statement, {
      confirmed = agreed[statement],
      max_rows = options.max_rows,
    })
    if err and err.code == client.NEEDS_CONFIRMATION then
      -- The connection was made a production one after this Neovim has read the list.
      if not agree(session.connection, { statement }) then
        util.say('it was not run')
        M.clear(buffer)
        return false
      end
      answer, err = execute(session, statement, { confirmed = true, max_rows = options.max_rows })
    end
    local rest = SHORTEST - (vim.uv.hrtime() - began) / 1000000
    if buffer and rest > 0 and #statements == 1 then
      async.sleep(math.ceil(rest))
    end
    local of = #statements > 1 and { number, #statements } or nil
    if err then
      if buffer and vim.api.nvim_buf_is_valid(buffer) then
        local cancelled = type(err.data) == 'table' and err.data.kind == 'cancelled'
        local position = type(err.data) == 'table' and err.data.position
        if position and position ~= vim.NIL and not cancelled then
          local line, column = place(statement, position)
          err.line = line
          vim.diagnostic.set(problems, buffer, {
            {
              lnum = line,
              col = column,
              end_lnum = line,
              end_col = column + 1,
              severity = vim.diagnostic.severity.ERROR,
              source = 'querent',
              message = util.one_line(err.message),
            },
          })
          mark(buffer, statement, '', 'QuerentError')
        else
          mark(buffer, statement, cancelled and 'cancelled' or 'failed', 'QuerentError')
        end
      end
      results.add_error(session, statement, err, { of = of, buffer = buffer })
      return false
    end
    if buffer then
      mark(buffer, statement, outcome(answer), 'QuerentOutcome')
    end
    totals.affected = totals.affected + (answer.affected or 0)
    totals.elapsed = totals.elapsed + answer.elapsedMs
    if answer.columns then
      shown = results.add(session, statement, answer, {
        of = of,
        buffer = buffer,
        many = options.max_rows ~= nil,
      })
    elseif number == #statements and not shown then
      results.add(session, statement, answer, {
        of = of,
        buffer = buffer,
        totals = #statements > 1 and totals or nil,
      })
    end
    if statement.class ~= 'read' then
      schema_changed = true
    end
  end
  -- The engine knows whether its catalog is still right, and answers from memory if so.
  if schema_changed and session.transaction == 'idle' then
    events.emit('catalog', session.connection)
  end
  return true
end

--- Ends the transaction of a session with `commit` or `rollback`.
function M.end_transaction(session, how)
  if session.transaction == 'idle' then
    util.say('there is no open transaction')
    return true
  end
  local answer, err = execute(session, { text = how, class = 'transaction' }, {})
  if not answer then
    util.warn(client.describe(err))
    return false
  end
  util.say(how == 'commit' and 'the changes are kept' or 'the changes are undone')
  events.emit('catalog', session.connection)
  return true
end

return M
