--- Runs statements of a buffer, one after the other, and shows in the text what became of them.
local async = require('querent.async')
local client = require('querent.client')
local config = require('querent.config')
local connections = require('querent.connections')
local events = require('querent.events')
local edit = require('querent.edit')
local float = require('querent.float')
local history = require('querent.history')
local parameters = require('querent.parameters')
local plan = require('querent.plan')
local problems = require('querent.problems')
local results = require('querent.results')
local sessions = require('querent.session')
local util = require('querent.util')

local execute = sessions.take_execute()
-- What decides whether a write runs. Others can't exchange these for their own any more.
local ask, wait, stopped, as_plan = float.ask, async.wait, sessions.stopped, plan.statement

local M = {}

local marks = vim.api.nvim_create_namespace('querent.run')

local function may_write(statement)
  return statement.class ~= 'read' and statement.class ~= 'transaction'
end

--- Grows for a buffer whenever its marks are cleared.
local ages = {}

--- What became of the statements of a buffer, by their marks: the `forms` of the text, from the longest
--- to the shortest, the `group`, and the `place` of the statement among the others.
local outcomes = {}

--- Holds the places of statements for what is still asked about them after an edit, see `follow`.
local followed = vim.api.nvim_create_namespace('querent.run.followed')

--- Takes away what earlier statements have left in the text.
function M.clear(buffer)
  ages[buffer] = (ages[buffer] or 0) + 1
  outcomes[buffer] = nil
  vim.api.nvim_buf_clear_namespace(buffer, marks, 0, -1)
  problems.set(buffer, nil)
end

--- Calls a function that asks the user something for an order, and goes back to insert mode if the
--- order was given there. Returns what the function returns.
local function while_typing(order, work, ...)
  local window = vim.api.nvim_get_current_win()
  local cursor = vim.api.nvim_win_get_cursor(window)
  local answer = work(...)
  if order.is_typing and vim.api.nvim_get_current_win() == window then
    -- Whoever ran this while typing goes on with that.
    pcall(vim.api.nvim_win_set_cursor, window, cursor)
    vim.cmd.startinsert({ bang = cursor[2] >= #vim.api.nvim_get_current_line() })
  end
  return answer
end

local function put_question(order, options)
  return while_typing(order, wait, function(done)
    ask(options, done)
  end)
end

--- Asks before something may change a production database, or every row of a table. Shows all of
--- the statements.
local function agree(order, statements)
  local connection, production = order.connection, order.rules.production
  local every = 0
  for _, statement in ipairs(statements) do
    every = every + (statement.everyRow and 1 or 0)
  end
  local lines, list = {}, {}
  local function say(text)
    table.insert(lines, text)
    list[#lines] = { { 0, #text, 'QuerentWarning' } }
  end
  local title, why = (production and 'PRODUCTION: ' or 'Every row: ') .. connection, nil
  if statements[1].plan then
    title, why = plan.warning(order, statements[1])
    say(why)
  elseif production then
    say(
      #statements == 1 and 'This statement may change the production database:'
        or ('These %d statements may change the production database:'):format(#statements)
    )
  end
  if every > 0 then
    local empties = statements[1].text:lower():find('^%s*truncate') ~= nil
    say(
      #statements > 1 and ('%d of them have no `where`, so they change every row.'):format(every)
        or empties and 'It deletes every row.'
        or 'It has no `where`, so it changes every row.'
    )
  end
  table.insert(lines, '')
  for _, statement in ipairs(statements) do
    for _, line in ipairs(vim.split(statement.text, '\r?\n')) do
      table.insert(lines, '  ' .. line)
    end
    if statement.everyRow and #statements > 1 then
      say('  ^ every row')
    end
    table.insert(lines, '')
  end
  lines[#lines] = nil
  return put_question(order, {
    title = title,
    lines = lines,
    marks = list,
    choices = { { key = 'y', text = 'Yes, run it on ' .. connection, value = true } },
    no = 'No, don\'t run it',
    danger = production,
  })
end

--- Where a position in the statement is in the buffer: line and byte, from 0. `position` counts
--- characters from 0.
local function place(statement, position)
  if statement.plan then
    statement, position = statement.explains, position - statement.ahead
  end
  position = parameters.source_position(statement, position)
  local before = vim.fn.strcharpart(statement.source or statement.text, 0, position)
  local _, breaks = before:gsub('\n', '')
  local start = statement.range.start
  if breaks == 0 then
    return start.line, start.character + #before
  end
  return start.line + breaks, #before:match('[^\n]*$')
end

--- How many columns are free behind a line from 0, in its last row on the screen.
local function room_behind(window, line)
  local info = vim.fn.getwininfo(window)[1]
  local room = info.width - info.textoff
  local used = vim.fn.virtcol({ line + 1, '$' }, false, window) - 1
  if not vim.wo[window].wrap then
    used = used - info.leftcol
  elseif used > 0 then
    used = (used - 1) % room + 1
  end
  -- Neovim leaves a column free there, and with `list` maybe one more for the sign at the end.
  local has_sign = vim.wo[window].list and vim.wo[window].listchars:find('eol:')
  return room - used - (has_sign and 2 or 1)
end

--- The outcomes of the statements that end in a line, in the order of these, and how long a form there is
--- room for: a number for `forms`. Nothing when not even the signs fit: some of them would seem to belong
--- to other statements.
local function outcomes_in(window, buffer, line)
  local all, most = {}, 0
  for _, at in ipairs(vim.api.nvim_buf_get_extmarks(buffer, marks, { line, 0 }, { line, -1 }, {})) do
    local its = outcomes[buffer][at[1]]
    if its then
      table.insert(all, its)
      most = math.max(most, #its.forms)
    end
  end
  if #all == 0 then
    return all
  end
  table.sort(all, function(one, other)
    return one.place < other.place
  end)
  local room = room_behind(window, line)
  for length = 1, most do
    -- Neovim leaves a column free between two.
    local width = #all - 1
    for _, its in ipairs(all) do
      width = width + util.width(its.forms[length] or '')
    end
    if width <= room then
      return all, length
    end
  end
  return {}
end

-- Each window draws the longest forms for which it has room, and never covers a letter: a condition that
-- can't be seen would make another statement of it. Done while drawing, so it is right after everything
-- that changes the room: another width, `wrap`, numbers, signs, scrolling.
vim.api.nvim_set_decoration_provider(marks, {
  on_win = function(_, _, buffer)
    return outcomes[buffer] ~= nil
  end,
  on_line = function(_, window, buffer, line)
    local all, length = outcomes_in(window, buffer, line)
    for _, its in ipairs(all) do
      if its.forms[length] ~= '' then
        vim.api.nvim_buf_set_extmark(buffer, marks, line, 0, {
          ephemeral = true,
          virt_text = { { its.forms[length], its.group } },
          virt_text_pos = 'eol',
          hl_mode = 'combine',
        })
      end
    end
  end,
})

vim.api.nvim_create_autocmd({ 'BufUnload', 'BufWipeout' }, {
  group = vim.api.nvim_create_augroup('querent.run', {}),
  callback = function(event)
    -- The marks go with the text, and a new text begins to count them from 1 again.
    outcomes[event.buf] = nil
    ages[event.buf] = event.event == 'BufUnload' and ages[event.buf] and ages[event.buf] + 1 or nil
  end,
})

--- The text at the place of a statement, and where that begins: line and column from 0.
local function text_of(buffer, statement)
  if not vim.api.nvim_buf_is_loaded(buffer) then
    return nil
  end
  local at = vim.api.nvim_buf_get_extmark_by_id(buffer, followed, statement.followed, { details = true })
  if not at[1] or at[3].invalid then
    return nil
  end
  local lines = vim.api.nvim_buf_get_text(buffer, at[1], at[2], at[3].end_row, at[3].end_col, {})
  return table.concat(lines, '\n'), at[1], at[2]
end

--- Takes hold of the places of statements before the first one runs. What is said about them later goes
--- there, and nowhere when the text has changed meanwhile: it would look as if another one had run.
local function bind(buffer, statements)
  for _, statement in ipairs(statements) do
    local from, to = statement.range.start, statement.range['end']
    statement.age = ages[buffer]
    statement.mark = vim.api.nvim_buf_set_extmark(buffer, marks, from.line, from.character, {
      end_row = to.line,
      end_col = to.character,
      strict = false,
      -- Another program can take its lines away, which changes no age. Then the mark goes too.
      invalidate = true,
      undo_restore = false,
    })
    statement.followed = vim.api.nvim_buf_set_extmark(buffer, followed, from.line, from.character, {
      end_row = to.line,
      end_col = to.character,
      strict = false,
      invalidate = true,
    })
    statement.as_bound = text_of(buffer, statement)
  end
end

--- Lets go of the places that nobody asks for any more.
local function unfollow(buffer, statements)
  if buffer and vim.api.nvim_buf_is_loaded(buffer) then
    for _, statement in ipairs(statements) do
      if statement.followed and not statement.is_asked_for then
        vim.api.nvim_buf_del_extmark(buffer, followed, statement.followed)
      end
    end
  end
end

--- Where a place in a statement is by now, also when the lines around it have changed. `line` and
--- `column` are those at the time when it began. Nothing when its own text is another one.
local function follow(buffer, statement, line, column)
  local now, from, character = text_of(buffer, statement)
  if not now or now ~= statement.as_bound then
    return nil
  end
  local start = statement.range.start
  return line + from - start.line, line == start.line and column + character - start.character or column
end

--- Where a statement is by now: its first line, the column there, its last line and the column there,
--- from 0. Nothing if its text has changed.
local function find(buffer, statement)
  if not buffer or not vim.api.nvim_buf_is_loaded(buffer) or not statement.age or statement.age ~= ages[buffer] then
    return nil
  end
  local at = vim.api.nvim_buf_get_extmark_by_id(buffer, marks, statement.mark, { details = true })
  if at[1] and not at[3].invalid then
    return at[1], at[2], at[3].end_row, at[3].end_col
  end
end

--- Marks the lines of a statement while it runs, or takes that away.
local function highlight(buffer, statement, is_running)
  local line, column, last, last_column = find(buffer, statement)
  if line then
    vim.api.nvim_buf_set_extmark(buffer, marks, line, column, {
      id = statement.mark,
      end_row = last,
      end_col = last_column,
      hl_group = is_running and 'QuerentRunning' or nil,
      priority = is_running and 300 or nil,
      strict = false,
      invalidate = true,
      undo_restore = false,
    })
  end
end

--- What can stand behind a statement, from the longest to the shortest: the `text` with the values that
--- it ran with, the `text`, the `short` one, and a `sign` for where there is no room for a word. The values
--- are in the title of the rows too. Each statement has as many, so that those in one line agree.
local function forms_of(statement, text, short, sign)
  local function spaced(form)
    return form == '' and '' or '  ' .. form
  end
  local longest = statement.with and '  ' .. text .. '   ' .. statement.with or spaced(text)
  return { longest, spaced(text), spaced(short), sign }
end

--- How long the highlight stays at least, so that one sees it.
local SHORTEST = 150

--- Says at the end of a statement what became of it, in the first of the `forms` for which there is room.
--- That comes with the rows and never later: while somebody has typed the first half of a key such as
--- `gg`, Neovim does nothing that waits. Only the highlight can stay a little longer.
local function mark_end(buffer, statement, forms, group)
  local _, _, last = find(buffer, statement)
  if not last then
    return
  end
  -- Its own mark, because this belongs behind the last line. The empty text makes Neovim draw it.
  local id = vim.api.nvim_buf_set_extmark(buffer, marks, last, 0, {
    virt_text = { { '' } },
    virt_text_pos = 'overlay',
    -- Another program can replace the line. The next one has nothing to do with this.
    invalidate = true,
    undo_restore = false,
  })
  outcomes[buffer] = outcomes[buffer] or {}
  outcomes[buffer][id] = { forms = forms, group = group, place = statement.mark }
  local rest = SHORTEST - (vim.uv.hrtime() - statement.began) / 1000000
  if rest <= 0 or statement.is_one_of_many then
    highlight(buffer, statement, false)
  else
    vim.defer_fn(function()
      highlight(buffer, statement, false)
    end, math.ceil(rest))
  end
end

--- What became of a statement, with and without its time.
local function outcome(answer, statement)
  local what = 'done'
  if statement.plan then
    what = statement.plan == 'shown' and 'planned, not run' or 'measured'
  elseif answer.columns then
    what = (answer.truncated and 'first ' or '') .. util.many(answer.rowCount, 'row')
  elseif answer.affected then
    what = util.many(answer.affected, 'row') .. ' changed'
  end
  return what .. ', ' .. util.duration(answer.elapsedMs), what
end

--- Errors about the way to the database, which say nothing about the statement.
local ON_THE_WAY = { 'tunnel', 'unreachable', 'authentication', 'tls', 'noDatabase', 'profile' }

--- Shows an error at its place in the text and in the results.
local function show_error(order, statement, err, options)
  local buffer = options.buffer
  local data = type(err.data) == 'table' and err.data or {}
  options.advice = err.advice
  if not err.advice and may_write(statement) and order.rules.access == 'read-only' and err.code == client.DATABASE then
    options.advice = ('`%s` is set to read-only. `:Querent edit %s` changes that.'):format(
      order.connection,
      order.connection
    )
  end
  if buffer and vim.list_contains(ON_THE_WAY, data.kind) then
    M.clear(buffer)
  elseif buffer then
    local cancelled = data.kind == 'cancelled'
    local became = cancelled and 'cancelled' or err.is_unknown and 'nobody knows whether it worked' or 'failed'
    if data.position and data.position ~= vim.NIL and data.position >= (statement.ahead or 0) and not cancelled then
      local line, column = place(statement, data.position)
      statement.is_asked_for = true
      err.where = function()
        return follow(buffer, statement, line, column)
      end
      local now, now_column = err.where()
      err.line = now
      -- A mark in a text that has changed since would stand at something else.
      problems.set(
        buffer,
        now and find(buffer, statement) and { line = now, column = now_column, message = util.one_line(err.message) }
      )
      -- The words of the database stand there already.
      mark_end(buffer, statement, forms_of(statement, '', '', ''), 'QuerentError')
    else
      mark_end(buffer, statement, forms_of(statement, became, became, err.is_unknown and '?' or '✗'), 'QuerentError')
    end
  end
  results.add_error(order, statement, err, options)
end

--- Sends `commit` or `rollback`. Returns whether that did what was asked for, and what to say.
local function finish(order, how)
  local session = order.session
  local answer, err = execute(order, { how = how, class = 'transaction' }, {})
  if not answer then
    return false, client.describe(err) .. (err.advice and '\n' .. err.advice or '')
  elseif session.transaction ~= 'idle' then
    return false, 'the transaction is still open'
  end
  local text = ({
    commit = 'the changes are kept',
    committed = 'the transaction is committed',
    rollback = 'the changes are undone',
    rolled_back = 'the transaction is rolled back',
  })[session.ended] or 'the transaction has ended'
  if sessions.warns(answer) then
    for _, notice in ipairs(answer.notices) do
      text = text .. '\n' .. notice.message
    end
    return how == 'rollback', text
  end
  return true, text
end

--- Ends the transaction of a session with `commit` or `rollback`. Returns whether that worked.
function M.end_transaction(session, how)
  if session.transaction == 'idle' then
    local lost = session.lost
    util.say(lost and sessions.LOST[lost] or 'there is no open transaction')
    session.lost = nil
    -- Whoever wanted to keep it has to see this before Neovim ends.
    return not (lost and how == 'commit')
  end
  local order = sessions.begin(session)
  if not order then
    util.warn('a statement is still running')
    return false
  end
  local worked, text = finish(order, how)
  sessions.finish(order)
  if worked then
    util.say(text)
  else
    util.warn(text)
  end
  events.emit('catalog', session.connection)
  return worked
end

--- Asks everything that has to be known before the first statement runs. Returns whether to go on,
--- and which statements the user has agreed to.
local function prepare(order, statements)
  local session = order.session
  local writes, every, agreed = {}, {}, {}
  for _, statement in ipairs(statements) do
    if may_write(statement) then
      table.insert(writes, statement)
      if statement.everyRow then
        table.insert(every, statement)
      end
    end
  end
  order.may_write = #writes > 0
  if session.lost then
    local first = statements[1].step
    if first == 'commit' or first == 'rollback' then
      local message = sessions.LOST[session.lost]
      session.lost = nil
      return false, #statements > 1 and message .. '. Nothing was run' or message
    elseif #writes > 0 and first ~= 'begin' then
      local go_on = put_question(order, {
        title = 'The transaction is lost',
        lines = {
          ('The open transaction on %s has ended without you.'):format(order.connection),
          session.lost == 'unsure'
              and 'Nobody knows whether its changes are kept, so look first.'
            or 'The database has undone its changes.',
          'What runs now is kept at once.',
        },
        choices = { { key = 'y', text = 'Run it without a transaction', value = true } },
        no = 'Don\'t run it',
        danger = order.rules.production,
      })
      if not go_on then
        return false, 'nothing was run'
      end
    end
    if #writes > 0 or first == 'begin' then
      session.lost = nil
    end
  end
  local questions = order.rules.production and writes
    or config.options.ask_without_where and every
    or {}
  local first_one = statements[1]
  if first_one.plan == 'measured' and may_write(first_one) or first_one.is_doubtful and order.rules.production then
    questions = statements
  end
  if #questions > 0 then
    if not agree(order, questions) then
      return false, 'nothing was run'
    end
    for _, statement in ipairs(questions) do
      agreed[statement] = order.rules.production
    end
  end
  if session.id and session.version ~= order.version and session.transaction ~= 'idle' then
    local how = put_question(order, {
      title = order.connection .. ' was changed',
      lines = {
        ('Somebody has changed the connection %s.'):format(order.connection),
        'The transaction of this file is still open with the old settings.',
        'It has to end before anything runs with the new ones.',
      },
      choices = {
        { key = 'c', text = 'Commit: keep its changes, then run', value = 'commit' },
        { key = 'r', text = 'Roll back: undo them, then run', value = 'rollback' },
      },
      no = 'Leave it open and run nothing',
      danger = order.rules.production,
    })
    if not how then
      return false, 'nothing was run'
    end
    -- In the old session, so without the version of the new settings.
    local old = { session = session, connection = order.connection }
    local worked, text = finish(old, how)
    if not worked then
      return false, text .. '\nNothing was run after that.'
    end
  end
  return true, agreed
end

--- Runs the statements of an order, up to the first error.
local function run_all(order, statements, agreed, options)
  local buffer = options.buffer
  local shown, totals, schema_changed = nil, { affected = 0, elapsed = 0 }, false
  --- `is_cancelled`: the one before these had begun, and what a cancelled one has done depends on
  --- the database.
  local function give_up(why, left, is_cancelled)
    local text = left == #statements and why .. ', so nothing was run'
      or left > 0 and ('%s, so the last %d of %d statements were not run'):format(why, left, #statements)
      or why
    util.warn(is_cancelled and text .. '. The one that ran was cancelled' or text)
    return false
  end
  for number, statement in ipairs(statements) do
    local why = stopped(order)
    if why then
      return give_up(why, #statements - number + 1)
    end
    statement.began, statement.is_one_of_many = vim.uv.hrtime(), #statements > 1
    highlight(buffer, statement, true)
    local before = order.session.transaction
    local entry = options.is_noted and history.begin(order, statement)
    local answer, err = execute(order, statement, {
      confirmed = agreed[statement],
      max_rows = options.max_rows,
      arranged = options.arranged,
      instead = options.instead,
    })
    if entry then
      -- The lines of a plan are no rows.
      history.finish(entry, answer and statement.plan and {} or answer, err)
    end
    local about = {
      of = #statements > 1 and { number, #statements } or options.instead and options.instead.of or nil,
      buffer = buffer,
      many = options.max_rows ~= nil,
      row = options.row,
      column = options.column,
      instead = options.instead,
      arranged = options.arranged,
      from = options.from,
      -- Some databases end a statement normally that somebody has cancelled.
      cancelled = order.cancelled,
    }
    if err and options.on_error then
      options.on_error(err)
      return false
    elseif err then
      local is_cancelled = err.code == 'stopped'
        or (type(err.data) == 'table' and err.data.kind == 'cancelled')
      if is_cancelled and order.session.closed then
        local had_begun = err.code ~= 'stopped'
        return give_up(stopped(order), #statements - number + (had_begun and 0 or 1), had_begun)
      elseif err.code == client.OUTDATED or err.code == client.NEEDS_CONFIRMATION then
        -- Somebody has changed the connection within this very moment.
        if buffer and vim.api.nvim_buf_is_valid(buffer) then
          M.clear(buffer)
        end
        async.go(connections.load)
        return give_up(
          ('`%s` has just been changed'):format(order.connection),
          #statements - number + 1
        )
      end
      show_error(order, statement, err, about)
      return false
    end
    if options.instead and options.instead.closed and answer.result then
      -- Somebody has closed the tab meanwhile.
      client.send('querent/release', { result = answer.result }, {}, function() end)
      return false
    end
    local long, short = outcome(answer, statement)
    mark_end(buffer, statement, forms_of(statement, long, short, '✓'), 'QuerentOutcome')
    local lost = before == 'open' and order.session.lost
    totals.affected = totals.affected + (answer.affected or 0)
    totals.elapsed = totals.elapsed + answer.elapsedMs
    if answer.columns then
      shown = results.add(order, statement, answer, about)
      if options.on_rows then
        options.on_rows(shown)
      end
    elseif number == #statements and not shown then
      about.totals = #statements > 1 and totals or nil
      results.add(order, statement, answer, about)
    end
    if statement.class ~= 'read' then
      schema_changed = true
    end
    if lost and number < #statements then
      -- The others were meant for the transaction.
      return give_up(sessions.LOST[lost], #statements - number)
    end
  end
  -- The engine knows whether its catalog is still right, and answers from memory if so.
  if schema_changed and order.session.transaction == 'idle' then
    events.emit('catalog', order.connection)
  end
  return true
end

--- Finds the statements of an order and runs them.
local function carry_out(order, what, options)
  -- What the plugin runs by itself, such as the first rows of a table, isn't for the history.
  options.is_from_file = options.buffer ~= nil
  options.is_noted = (options.is_from_file or options.is_noted) and options.plan ~= 'shown'
  local found, err = client.request('querent/statements', {
    connection = order.connection,
    text = what.text,
    position = what.position,
    range = what.range,
  })
  if not found then
    util.warn(client.describe(err))
    return false
  end
  order.version, order.rules, order.is_typing = found.version, found.rules, options.is_typing
  if options.version and options.version ~= order.version then
    local is_gone = options.instead and options.instead.gone
    util.warn(
      -- Each engine has versions of its own, so nobody knows whether something has changed.
      (is_gone and '`%s` may have been changed since, so these rows could come from somewhere else. Run the statement itself again'
        or '`%s` has been changed since, so these rows would come from somewhere else. Run the statement itself again'):format(
        order.connection
      )
    )
    return false
  end
  local known = connections.get(order.connection)
  if known and not vim.deep_equal(known.rules, order.rules) then
    -- The bar has to show what the engine has just said.
    known.rules = order.rules
    events.emit('connections')
  end
  local statements = found.statements
  if #statements == 0 then
    util.say('there is no statement here')
    return false
  elseif options.plan and #statements > 1 then
    util.say(('a plan is for one statement, and there are %d in these lines'):format(#statements))
    return false
  end
  if options.is_from_file and config.options.ask_parameters then
    -- First, so that every question and the history have the statement that runs.
    local why
    local does = { shown = 'explains', measured = 'measures' }
    statements, why = parameters.fill(order, statements, what.on_ready, does[options.plan])
    why = why or stopped(order)
    if not statements or why then
      util.say(why)
      return false
    end
  end
  if options.plan then
    local statement, why = as_plan(order, statements[1], options.plan)
    why = why or stopped(order)
    if why then
      util.warn(why)
      return false
    end
    statements = { statement }
  end
  what.on_ready()
  if what.needs_escapes then
    statements[1].needsEscapes = true
  end
  statements[1].title = what.title
  if options.is_noted then
    history.prepare(order.connection)
  end
  local buffer = options.buffer
  if buffer then
    if not vim.api.nvim_buf_is_loaded(buffer) or vim.b[buffer].changedtick ~= options.tick then
      -- The order stays as it was, but its places in the text are wrong now.
      options.buffer = nil
    else
      M.clear(buffer)
      bind(buffer, statements)
      order.bound = statements
    end
  end
  local choices = {}
  local put_back = results.remember()
  if options.is_automatic and (options.instead.unsaved > 0 or options.instead.closed) then
    return false
  end
  for _, statement in ipairs(statements) do
    -- Its rows would take the place of those that somebody has changed.
    local tab = options.instead or results.last_of(order.session, statement.text)
    local has_answer = tab and tab.may_go and tab.may_go == tab.turn
    if tab and not has_answer and not options.is_automatic and not choices[tab] then
      choices[tab] = while_typing(order, edit.decide, tab, 'Run it again')
      if not choices[tab] then
        util.say('nothing was run')
        return false
      end
    end
  end
  local go_on, agreed = prepare(order, statements)
  if not go_on then
    if next(choices) then
      put_back()
    end
    util.say(agreed)
    return false
  end
  -- After the last question. What is thrown away goes when the new rows are there.
  for tab, choice in pairs(choices) do
    if choice == 'save' and not while_typing(order, edit.save, tab, order) then
      return false
    end
    tab.may_go = choice == 'discard' and tab.decided or tab.may_go
  end
  local worked = run_all(order, statements, agreed, options)
  for tab in pairs(choices) do
    tab.may_go = nil
  end
  return worked
end

--- Runs statements in a session, up to the first error. Has to be called with `async.go`.
---
--- `what` has the `text` as it was when the user asked for it, and maybe a `position` for the
--- statement there, or a `range`. The engine finds the statements in it, not in a copy of the
--- buffer that it has from before. `needs_escapes`: see `querent/follow`. `title` is for the tab.
---
--- `what.on_ready` is called when the user can go on: a window waits for them, or nothing more does.
---
--- - `buffer` and `tick`: where the text is from, and its `changedtick` then
--- - `is_typing`: the key came in insert mode
--- - `max_rows`: instead of the usual limit
--- - `row` and `column`: where the cursor goes in the results
--- - `instead`: the result whose place the rows take
--- - `arranged`: the `filter` and the `order` that these rows get, see `arrange.lua`
--- - `on_error`: gets an error of the statement, which then isn't shown in a tab
--- - `on_rows`: gets the tab with the rows
--- - `from`: the result from which the user has come, see `follow.lua`
--- - `is_noted`: for the history, also without a `buffer`
--- - `plan`: `shown` or `measured`. Not the statement itself, but how the database runs it, see `plan.lua`
--- - `version`: of the connection that the user means, if it isn't the present one
---
--- Returns whether all of them worked.
function M.run(session, what, options)
  util.clear_message()
  what.on_ready = what.on_ready or function() end
  local order = sessions.begin(session)
  if not order then
    local message = util.warn(
      session.closed and 'this session has ended'
        or 'the statement before is still running. `:Querent cancel` cancels it'
    )
    if session.order then
      session.order.complaint = message
    end
    return false
  end
  -- Not a deep copy: `instead` is the tab itself.
  local ok, worked = xpcall(carry_out, debug.traceback, order, what, vim.tbl_extend('force', {}, options or {}))
  -- Whatever happens, the next statement can run.
  sessions.finish(order)
  unfollow(options and options.buffer, order.bound or {})
  what.on_ready()
  if order.complaint then
    -- It isn't true any more.
    util.clear_message(order.complaint)
  end
  if not ok then
    error(worked, 0)
  end
  return worked
end

return M
