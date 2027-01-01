--- Another order for the rows of a result, and only those with a condition.
---
--- The engine sorts what it has completely. Everything else is up to the database, which runs the
--- statement of the tab once more with something around it, see `querent/arrange`. In both cases the
--- rows are a new result in the place of the old one, and never the old one in another order: changes
--- know their rows by number.
---
--- `tab.arranged` has the `filter`, as somebody has typed it, the `order` with its `column` and whether
--- it is `descending`, and the `total`, how many rows there are without the filter, if that is known.
--- `tab.sql` stays the statement of the file.
---
--- While it gets other rows, `tab.is_arranging` says so in words, and `tab.pending` is what these will
--- have. `tab.asked` belongs to a tab and to all that take its place:
---
--- - `conditions`: what somebody has typed for them, with the newest at the end
--- - `draft`: a condition that isn't the filter of any rows yet, as `text`, maybe with its `problem`
--- - `turn`: belongs to the last one who wants other rows. Whoever has another one was replaced
--- - `waiting`: the same, as long as what ran before has to end first
local async = require('querent.async')
local client = require('querent.client')
local completion = require('querent.completion')
local config = require('querent.config')
local edit = require('querent.edit')
local events = require('querent.events')
local float = require('querent.float')
local grid = require('querent.grid')
local keys = require('querent.keys')
local picker = require('querent.picker')
local sessions = require('querent.session')
local typing = require('querent.typing')
local util = require('querent.util')

local M = {}

local marks = vim.api.nvim_create_namespace('querent.arrange')

--- How long the next keys wait for the new rows, in milliseconds. They are meant for these. Whoever
--- waits longer wants to look around in the old ones. Tests that type ahead wait as long as it takes.
M.HOLD = 500

--- It needs this module.
local function results()
  return require('querent.results')
end

-- What the first line says

--- What a tab keeps of a filter and an order, or nothing without both.
function M.state(wanted)
  if not wanted or not (wanted.filter or wanted.order) then
    return nil
  end
  return { filter = wanted.filter, order = wanted.order, total = wanted.filter and wanted.total or nil }
end

--- `30 of 120 rows`, if it is known how many there are without the filter.
function M.count(tab)
  local total = tab.arranged and tab.arranged.total
  -- Somebody else can have added some since.
  if total and total >= tab.count then
    return ('%s of %s'):format(util.count(tab.count), util.many(total, 'row'))
  end
end

--- The name of a column for a sentence. Some have none.
local function name_of(tab, column)
  local name = util.one_line(tab.columns[column].name)
  return vim.trim(name) ~= '' and util.shorten(name, 24) or 'column ' .. column
end

local WHERE, BY = 'where ', 'by '
--- In front of the order of rows that are only the first ones: the others were sorted too.
local OF_ALL = 'of all '
--- So much of a condition stays at least, where there is little room. Before it gets shorter than
--- `ENOUGH`, the order goes.
local LEAST, ENOUGH = 12, 30
local SORTING, FILTERING, ALL, MORE = 'sorting…', 'filtering…', 'getting all rows…', 'getting more…'
--- The title of a question before it, and what is happening to the rows.
local ASKS = {
  [SORTING] = 'Sort the rows',
  [FILTERING] = 'Filter the rows',
  [ALL] = 'Take the filter away',
  [MORE] = 'Get more rows',
}
local HAPPENS = { [SORTING] = 'sorted', [FILTERING] = 'filtered', [ALL] = 'read again', [MORE] = 'read again' }
--- So many conditions are remembered for a tab.
local MOST_CONDITIONS = 50

--- What the line says about the filter and the order. `is_short` where there is no room.
function M.parts(tab, is_short)
  local its, parts = tab.arranged or {}, {}
  if its.filter then
    table.insert(parts, WHERE .. vim.trim(util.one_line(its.filter)))
  end
  if its.order then
    local text = BY .. name_of(tab, its.order.column) .. ' ' .. grid.arrow(its.order)
    table.insert(parts, (tab.truncated and OF_ALL or '') .. (is_short and '' or 'sorted ') .. text)
  end
  return parts
end

--- The parts of a short line as they fit into its `room`, as far as that is possible: without the order,
--- which the header shows too, and with less of the condition. Also returns whether they do fit.
function M.fit(parts, room)
  parts = vim.list_slice(parts)
  local where, by
  for index, part in ipairs(parts) do
    where = where or vim.startswith(part, WHERE) and index or nil
    by = by or (vim.startswith(part, BY) or vim.startswith(part, OF_ALL .. BY)) and index or nil
  end
  local function missing()
    return util.width(table.concat(parts, ' · ')) - room
  end
  if by and missing() > (where and math.max(0, util.width(parts[where]) - ENOUGH) or 0) then
    table.remove(parts, by)
  end
  if where and missing() > 0 then
    parts[where] = util.shorten(parts[where], math.max(LEAST, util.width(parts[where]) - missing()))
  end
  return parts, missing() <= 0
end

--- Where the condition is in the line, for a click on it: the columns of the screen and the key that
--- does the same. `before` is what stands in front of the `parts`.
function M.hint(tab, before, parts)
  if not tab.arranged or not tab.arranged.filter then
    return nil
  end
  local at = util.width(before)
  for _, part in ipairs(parts) do
    if vim.startswith(part, WHERE) then
      return { at, at + util.width(part), 'filter' }
    end
    at = at + util.width(part .. ' · ')
  end
end

--- Whether to offer a filter. The engine knows better, and says why it doesn't work for a statement such
--- as `explain`.
function M.can_filter(tab)
  return tab.class == 'read' and tab.database ~= 'redis' and not tab.plan
end

--- Whether there is a filter to take away, or there will be one in a moment.
function M.is_filtered(tab)
  local its = tab.is_arranging and tab.pending or tab.arranged
  return its ~= nil and its.filter ~= nil
end

--- What the name of a tab gets that shows only some rows.
function M.mark(tab)
  return tab.arranged and tab.arranged.filter and ' ▽' or ''
end

--- Whether to offer another order, which the engine makes by itself when it has all rows.
function M.can_sort(tab)
  return not tab.plan and (not tab.truncated or M.can_filter(tab))
end

--- Rows were added or deleted, and saved. How many there are by now is up to the database, which can
--- have deleted more with them.
function M.adjust(tab, by)
  if by ~= 0 then
    tab.is_recounted = true
    if tab.arranged then
      tab.arranged.total = nil
    end
  end
end

--- Whether the rows of an answer were asked for with another filter or order than those of `tab`.
function M.is_other(tab, wanted)
  local its = tab.arranged or {}
  wanted = wanted or {}
  local is_sorted = not vim.deep_equal(its.order, wanted.order)
  return is_sorted or its.filter ~= wanted.filter, is_sorted
end

-- What somebody has asked for

--- See at the top.
function M.asked(tab)
  tab.asked = tab.asked or { conditions = {} }
  return tab.asked
end

--- `tab` takes the place of `old`. If the statement has just run again from the file, `is_new`, it begins
--- without what was typed, but that is still among the earlier conditions.
function M.hand_over(old, tab, is_new)
  tab.asked = tab.asked or old.asked
  if is_new and tab.asked then
    tab.asked.draft = nil
  end
end

local function remember(asked, condition)
  if vim.trim(condition) == '' then
    return
  end
  asked.conditions = vim.tbl_filter(function(other)
    return other ~= condition
  end, asked.conditions)
  table.insert(asked.conditions, condition)
  if #asked.conditions > MOST_CONDITIONS then
    table.remove(asked.conditions, 1)
  end
end

-- Getting the rows

--- The tab that has the place of this one by now.
local function latest(tab)
  while tab.successor do
    tab = tab.successor
  end
  return tab
end

--- Why the file of a tab can't read its rows again, if it has another connection by now.
local function from_elsewhere(tab)
  if tab.connection ~= tab.session.connection then
    return ('these rows are from %s, but the file has the connection %s now'):format(
      tab.connection,
      tab.session.connection
    )
  end
end

--- Sorts in the engine, which needs all rows for that. Returns whether it has, or an error.
local function in_engine(tab, wanted)
  local order = wanted.order
  local answer, err = client.request('querent/sort', {
    result = tab.id,
    order = order and { column = order.column - 1, descending = order.descending },
  }, { quiet = true })
  if not answer then
    return false, err
  elseif tab.closed then
    client.send('querent/release', { result = answer.result }, {}, function() end)
    return true
  end
  results().add(
    {
      session = tab.session,
      connection = tab.connection,
      version = tab.version,
      rules = { production = tab.production, kind = tab.database },
    },
    { text = tab.sql, source = tab.written, class = tab.class },
    {
      result = answer.result,
      rows = answer.rows,
      rowCount = answer.rowCount,
      columns = tab.columns,
      table = tab.table,
      notices = tab.notices,
      elapsedMs = tab.elapsed,
      affected = tab.affected,
    },
    { instead = tab, arranged = wanted, of = tab.of, many = tab.many, cancelled = tab.was_cancelled }
  )
  return true
end

--- Runs the statement with the filter and the order around it, or as it is without both. The engine
--- refuses that where it could mean other tables by now. Returns whether that has worked, or an error.
--- Has to be called with `async.go`. See `M.again` for the options.
local function in_database(tab, wanted, options)
  local why = from_elsewhere(tab)
    -- Otherwise a production database would be the reason for a question first.
    or tab.class ~= 'read' and 'the statement would have to run once more, and it may change something'
  if why then
    return false, { message = why }
  end
  local err
  tab.is_awaited = true
  results().show_info(tab)
  local ok, worked = pcall(require('querent.run').run, tab.session, { text = tab.sql }, {
    arranged = wanted or {},
    instead = tab,
    version = tab.version,
    max_rows = (options.many or tab.many) and results().MANY or nil,
    is_automatic = options.is_automatic,
    on_error = function(problem)
      err = problem
    end,
  })
  -- Whatever happens: closing the tab would cancel what runs then.
  tab.is_awaited = nil
  if not ok then
    error(worked, 0)
  end
  return worked, err
end

--- Runs the statement of a tab once more, with the filter and the order that it has. Has to be called
--- with `async.go`. With `is_automatic`, nobody has asked for it, so it asks nothing either.
function M.again(tab, options)
  local _, err = in_database(tab, tab.arranged, options)
  if err then
    util.warn(client.describe(err))
  end
end

local function is_cancelled(err)
  return err.code == 'stopped' or type(err.data) == 'table' and err.data.kind == 'cancelled'
end

--- Whether the rows of a tab can be read again at all. Says so if not.
local function is_possible(tab)
  -- Without the engine from before, nobody knows whether the connection is still the one that it was.
  local why = from_elsewhere(tab) or tab.gone and sessions.NOT_THERE
  if why then
    util.warn(why)
    return false
  end
  return true
end

--- The steps of a plan mean something only in their order, and only together. Says so for one.
local function is_plan(tab)
  if tab.plan then
    util.say('these are the steps of a plan. They stay together and in their order')
  end
  return tab.plan ~= nil
end

--- Whether the rows of a tab can be exchanged at this moment. Says so if not.
local function is_free(tab)
  if not is_possible(tab) then
    return false
  end
  if tab.is_saving then
    -- Most are saved before the next key comes.
    util.hold(function()
      return not tab.is_saving
    end, 1500)
  end
  if tab.is_saving or tab.is_arranging then
    local key = (tab.is_saving or tab.is_awaited) and keys.first('results', 'cancel')
    util.warn(
      ('these rows are just being %s.%s'):format(
        tab.is_saving and 'saved' or HAPPENS[tab.is_arranging],
        key and (' %s cancels that'):format(key) or ''
      )
    )
    return false
  end
  return true
end

--- Cancels what runs in the session of a tab, and what only waits for its end.
function M.cancel(tab)
  if tab.asked then
    tab.asked.waiting = nil
  end
  sessions.cancel(tab.session)
end

--- Waits until nothing happens to the rows of a tab any more, and cancels what somebody wants to have
--- replaced. Returns the tab that has its place by then, and the filter and the order that it would have
--- got, if there was something. Has to be called with `async.go`.
local function settle(tab)
  local pending = tab.is_arranging and tab.pending or nil
  while tab.is_arranging or tab.is_awaited or tab.is_saving do
    local order = tab.is_awaited and tab.session.order
    -- An open transaction survives that, see `querent_rows` in the engine.
    if order and not order.cancelled then
      sessions.cancel(tab.session)
    end
    async.sleep(5)
  end
  return latest(tab), pending
end

--- Gets other rows for a tab. `what` is one of the words above, such as `SORTING`. `change` gets the
--- filter and the order from before and the tab, and returns the new ones. What runs for these rows
--- already is replaced.
---
--- Calls `done` at the end: whether it has worked, and if not, maybe with an error. Without one, the
--- user knows already why the rows are still the same. Whoever was replaced hears nothing.
local function apply(tab, what, change, done)
  local asked, turn = M.asked(tab), {}
  asked.turn, asked.waiting = turn, turn
  local is_done, is_held, worked, err = false, true, false, nil
  local function work()
    local pending
    tab, pending = settle(tab)
    if asked.turn ~= turn then
      return
    elseif asked.waiting ~= turn then
      err = { code = 'stopped' }
      return
    end
    asked.waiting = nil
    local choice = edit.decide(tab, ASKS[what])
    if not choice or choice == 'save' and not edit.save(tab) then
      return
    end
    -- Saving can have read the rows again.
    tab = latest(tab)
    if tab.closed or asked.turn ~= turn then
      return
    end
    -- The changes go when the rows come that take their place, but only those that were there when
    -- the user gave them up.
    tab.may_go = choice == 'discard' and tab.decided or nil
    local wanted = change(pending or tab.arranged or {}, tab)
    tab.is_arranging, tab.pending = what, wanted
    results().show_info(tab)
    local ok, why = xpcall(function()
      if what == SORTING then
        worked, err = in_engine(tab, wanted)
      end
      if what ~= SORTING or err and (err.code == client.REFUSED or err.code == client.NOT_FOUND) then
        worked, err = in_database(tab, wanted, { many = what == MORE })
      end
    end, debug.traceback)
    -- Whatever happens, the rows can be sorted and filtered again.
    tab.is_arranging, tab.pending, tab.may_go = nil, nil, nil
    results().show_info(tab)
    if not ok then
      error(why, 0)
    end
  end
  local function finish()
    if asked.turn ~= turn then
      return
    end
    if err and is_cancelled(err) then
      if not tab.closed then
        util.say('cancelled. These are the rows of before')
      end
      err = nil
    end
    done(worked, err)
  end
  local asks = tab.unsaved > 0
  async.go(function()
    work()
    is_done = true
    if not is_held then
      finish()
    end
  end)
  -- A question needs its keys, and with more rows the first ones are still the same.
  local _, is_interrupted = util.hold(function()
    return is_done or asks or what == MORE
  end, M.HOLD)
  is_held = false
  if is_done then
    finish()
  elseif is_interrupted then
    M.cancel(tab)
  end
end

--- Gets as many rows as there is room for.
function M.more(tab)
  util.clear_message()
  if not is_free(tab) then
    return
  end
  apply(tab, MORE, function(its)
    return its
  end, function(_, err)
    if err then
      util.warn('can\'t get more rows: ' .. client.describe(err))
    end
  end)
end

-- Whoever has cancelled sees that, also when the database takes some time for it.
events.on('sessions', function()
  for _, session in ipairs(sessions.all) do
    for _, tab in ipairs(session.tabs) do
      if tab.is_awaited then
        results().show_info(tab)
      end
    end
  end
end)

-- Sorting

--- Sorts by a column: up, then down, then as the rows were. Nobody has to wait in between.
function M.sort(tab, column)
  util.clear_message()
  if is_plan(tab) or not (tab.is_arranging == SORTING and is_possible(tab) or is_free(tab)) then
    return
  end
  apply(tab, SORTING, function(its)
    local before = its.order and its.order.column == column and its.order or nil
    local order = { column = column, descending = before ~= nil }
    if before and before.descending then
      order = nil
    end
    return { filter = its.filter, order = order, total = its.total }
  end, function(_, err)
    if err then
      util.warn('the rows can\'t be sorted: ' .. client.describe(err))
    end
  end)
end

--- Sorts by the column under the cursor.
function M.sort_here()
  local place = results().place(true)
  if place and place.column then
    M.sort(place.tab, place.column)
  elseif place then
    util.say('there are no rows to sort')
  end
end

-- The line with the condition

--- The buffer in which somebody types a condition, and what pastes into it.
local open_input, put_in
--- For which rows that is, as `asked`, and a function that `shows` a problem with a text, if that is still
--- what stands there.
local open_line_now

local paste, pasted = vim.paste, {}
vim.paste = function(lines, phase)
  if not open_input or vim.api.nvim_get_current_buf() ~= open_input then
    return paste(lines, phase)
  end
  if util.swallows_paste() then
    return true
  end
  if phase < 2 then
    pasted = { '' }
  end
  -- The first line of a part goes on with the last one of the part before.
  pasted[#pasted] = pasted[#pasted] .. (lines[1] or '')
  vim.list_extend(pasted, lines, 2)
  if phase == -1 or phase == 3 then
    put_in(table.concat(pasted, '\n'))
  end
  return true
end

--- What the keys do, from the longest to the shortest. The line shows the first one that fits.
--- `has_later`: Down brings the value under the cursor, because something else stands in the line.
local function hints_of(has_filter, has_earlier, has_later)
  local all = has_filter and 'Ctrl-U Enter shows all rows, ' or ''
  local up = has_earlier and 'Up has earlier ones, ' or ''
  local down = has_later and 'Down has the value here, ' or ''
  return {
    'Enter filters, ' .. all .. up .. down .. 'Esc leaves ',
    'Enter filters, ' .. up .. down .. 'Esc leaves ',
    'Enter filters, ' .. (has_later and down or up) .. 'Esc leaves ',
    'Enter filters, Esc leaves ',
  }
end

--- The error of a condition, in a small window below the names of the columns, which one may need now.
local function show_problem(window, text)
  local room = vim.api.nvim_win_get_width(window)
  local lines = {}
  for _, line in ipairs(util.wrap(text, room - 2)) do
    table.insert(lines, ' ' .. line)
  end
  local buffer = vim.api.nvim_create_buf(false, true)
  vim.bo[buffer].bufhidden = 'wipe'
  vim.api.nvim_buf_set_lines(buffer, 0, -1, false, lines)
  local highlights = {}
  for index, line in ipairs(lines) do
    highlights[index] = { { 0, #line, 'QuerentError' } }
  end
  float.highlight(buffer, highlights)
  local over = vim.api.nvim_open_win(buffer, false, {
    relative = 'win',
    win = window,
    row = 2,
    col = 0,
    width = room,
    height = math.min(#lines, math.max(1, vim.api.nvim_win_get_height(window) - 2)),
    style = 'minimal',
    border = 'none',
    focusable = false,
    noautocmd = true,
    zindex = 55,
  })
  vim.wo[over].winhighlight = util.FLOAT
  return over
end

--- Opens the line over the first one of a window with rows.
---
--- - `text`: what it begins with
--- - `problem`: an error of this very text
--- - `is_by_itself`: nobody has pressed a key for it
--- - `earlier`: what Up brings, with the newest at the end
--- - `later`: what Down brings
--- - `has_filter`: an empty line means something
---
--- Calls `done` with what is typed, once the keys belong to the rows again. Without Enter, it calls `left`
--- instead and at once.
local function open_line(tab, window, how, left, done)
  local text, problem = how.text, how.problem
  local before = typing.remember()
  local input = vim.api.nvim_create_buf(false, true)
  vim.bo[input].bufhidden = 'wipe'
  vim.bo[input].syntax = 'sql'
  picker.no_completion(input)
  local width = vim.api.nvim_win_get_width(window)
  local line = vim.api.nvim_open_win(input, true, {
    relative = 'win',
    win = window,
    row = 0,
    col = 0,
    width = width,
    height = 1,
    style = 'minimal',
    border = 'none',
    zindex = 60,
  })
  vim.wo[line].winhighlight = util.FLOAT
  vim.wo[line].wrap = false
  -- There is more at the left or at the right.
  vim.wo[line].list = true
  vim.wo[line].listchars = 'precedes:…,extends:…,tab:  '
  vim.wo[line].statuscolumn = ('%%#%s# %s%%*'):format(tab.production and 'QuerentProduction' or 'QuerentTitle', WHERE)
  -- A line break is a zero byte here, which no condition can have.
  vim.wo[line].conceallevel = 2
  vim.wo[line].concealcursor = 'nivc'
  vim.fn.matchadd('Conceal', '\\%x00', 10, -1, { conceal = '↵', window = line })

  local finished, over, last = false, nil, text
  local entries = vim.list_extend(vim.list_slice(how.earlier), { text })
  local entry = #entries
  vim.list_extend(entries, how.later)
  --- Keys were lost that came before anybody can have read this.
  local has_dropped = false

  local function typed()
    local lines = vim.api.nvim_buf_get_lines(input, 0, -1, false)
    if #lines > 1 then
      -- From a register.
      local all = util.without_last_break(table.concat(lines, '\n')):gsub('\n', '\0')
      vim.api.nvim_buf_set_lines(input, 0, -1, false, { all })
      vim.api.nvim_win_set_cursor(line, { 1, #all })
      lines = { all }
    end
    return (lines[1]:gsub('%z', '\n'))
  end

  local function write(new, at)
    new = new:gsub('\n', '\0')
    vim.api.nvim_buf_set_lines(input, 0, -1, false, { new })
    vim.api.nvim_win_set_cursor(line, { 1, at or #new })
  end

  local function forget_problem()
    problem = nil
    if over then
      pcall(vim.api.nvim_win_close, over, true)
      over = nil
    end
  end

  --- What stands behind the text: what the keys do, and where the error is.
  local function draw()
    vim.api.nvim_buf_clear_namespace(input, marks, 0, -1)
    local now = typed()
    if problem and problem.at and problem.at < #now then
      local word = now:match('^[%w_\128-\255]+', problem.at + 1) or now:sub(problem.at + 1, problem.at + 1)
      vim.api.nvim_buf_set_extmark(input, marks, 0, problem.at, {
        end_col = problem.at + #word,
        hl_group = 'QuerentError',
        priority = 300,
      })
    end
    local room = width - util.width(' ' .. WHERE) - util.width(now) - 3
    local hint = has_dropped and 'What you typed came too early and isn\'t taken '
      or config.options.hints and vim.iter(hints_of(how.has_filter, entry > 1, #how.later > 0 and entry == #how.earlier + 1)):find(function(its)
        return util.width(its) <= room
      end)
    if hint then
      vim.api.nvim_buf_set_extmark(input, marks, 0, 0, {
        virt_text = { { hint, has_dropped and 'QuerentWarning' or 'QuerentDim' } },
        virt_text_pos = 'right_align',
      })
    end
  end

  --- Closes the line. `answer` is the condition after Enter.
  local function finish(answer)
    if finished then
      return
    end
    finished = true
    open_input, open_line_now = nil, nil
    if not answer then
      left(vim.api.nvim_buf_is_valid(input) and typed() or last)
    end
    forget_problem()
    if vim.api.nvim_win_is_valid(window) and vim.api.nvim_win_get_buf(window) ~= before.buffer then
      -- Other rows have come meanwhile, which have a place of their own for the cursor.
      before = vim.api.nvim_win_call(window, typing.remember)
      before.was_typing = false
    end
    pcall(vim.api.nvim_win_close, line, true)
    typing.back(before, function()
      if answer then
        done(answer)
      end
    end)
  end

  local at = problem and problem.at or #text
  write(text, at)

  local function map(list, work)
    for _, key in ipairs(list) do
      vim.keymap.set({ 'i', 'n' }, key, work, { buffer = input, nowait = true })
    end
  end
  local function press(key)
    vim.api.nvim_feedkeys(vim.keycode(key), 'ni', false)
  end

  local list = completion.for_line(input, typed, function(now, position, answer)
    client.send('querent/completeCondition', { result = latest(tab).id, text = now, position = position }, {}, answer)
  end)

  map({ '<CR>' }, function()
    if completion.chosen() then
      press('<C-y>')
      return
    end
    -- The word `where` is there already.
    finish((typed():gsub('^%s*[wW][hH][eE][rR][eE]%f[^%w_]%s*', '')))
  end)
  --- Goes through the list, or else to an earlier or later condition. What was changed in one of them
  --- stays there.
  local function step(by, key)
    return function()
      if vim.fn.pumvisible() == 1 then
        press(key)
        return
      end
      entries[entry] = typed()
      if entries[entry + by] then
        entry = entry + by
        list.expect(entries[entry])
        write(entries[entry])
        forget_problem()
        draw()
      end
    end
  end
  map({ '<Up>', '<C-p>' }, step(-1, '<Up>'))
  map({ '<Down>', '<C-n>' }, step(1, '<Down>'))
  map({ '<Tab>', '<C-Space>' }, function()
    if vim.fn.pumvisible() == 1 then
      press(completion.chosen() and '<C-y>' or '<C-n><C-y>')
    else
      list.ask(true)
    end
  end)
  map({ '<S-Tab>' }, function()
    if vim.fn.pumvisible() == 1 then
      press('<C-p>')
    end
  end)
  map({ '<Esc>', '<C-c>' }, function()
    if vim.fn.pumvisible() == 1 then
      -- As in other programs, the list goes first. Nobody loses a condition with it.
      press('<C-e>')
    else
      finish(nil)
    end
  end)
  map({ '<C-u>' }, function()
    write('')
    forget_problem()
    draw()
  end)
  map({ '<LeftMouse>', '<2-LeftMouse>', '<RightMouse>' }, function()
    local mouse = vim.fn.getmousepos()
    if mouse.winid == line then
      vim.api.nvim_win_set_cursor(line, { 1, math.max(0, mouse.column - 1) })
    elseif not completion.is_under(mouse) then
      finish(nil)
      -- The click does what it would have done without the line. It comes before the keys that are
      -- waiting, such as its own end.
      vim.api.nvim_feedkeys(vim.keycode('<C-Bslash><C-n><LeftMouse>'), 'mi', false)
    end
  end)
  map({ '<LeftRelease>', '<2-LeftRelease>', '<LeftDrag>', '<RightRelease>', '<MiddleMouse>' }, function() end)

  vim.api.nvim_create_autocmd({ 'TextChangedI', 'TextChanged', 'TextChangedP' }, {
    buffer = input,
    callback = function()
      local now = typed()
      if now ~= last then
        last, has_dropped = now, false
        forget_problem()
      end
      draw()
    end,
  })
  vim.api.nvim_create_autocmd('BufLeave', {
    buffer = input,
    once = true,
    callback = vim.schedule_wrap(function()
      finish(nil)
    end),
  })
  open_input = input
  open_line_now = {
    asked = M.asked(tab),
    shows = function(about, its)
      if typed() ~= about then
        return false
      end
      forget_problem()
      problem = its
      over = show_problem(window, its.text)
      draw()
      return true
    end,
  }
  put_in = function(new)
    new = util.without_last_break(new):gsub('\r?\n', '\0')
    local column = vim.api.nvim_win_get_cursor(line)[2]
    vim.api.nvim_buf_set_text(input, 0, column, 0, column, { new })
    vim.api.nvim_win_set_cursor(line, { 1, column + #new })
  end

  if problem then
    over = show_problem(window, problem.text)
  end
  draw()
  vim.cmd.startinsert({ bang = at >= #text })
  if how.is_by_itself then
    -- What is typed just now was meant for the rows.
    util.swallow(function()
      if not finished and not has_dropped then
        has_dropped = true
        draw()
      end
    end)
  end
end

local ask

--- Shows only the rows for which a condition is true, or all rows without one.
local function filter(tab, condition)
  local asked, is_all = M.asked(tab), vim.trim(condition) == ''
  asked.draft = nil
  remember(asked, condition)
  apply(tab, is_all and ALL or FILTERING, function(its, now)
    local total = its.total
    if not its.filter then
      total = not now.truncated and not now.is_recounted and now.count or nil
    end
    return { filter = not is_all and condition or nil, order = its.order, total = total }
  end, function(has_worked, err)
    if has_worked then
      return
    end
    tab = latest(tab)
    local problem
    if err then
      local data = type(err.data) == 'table' and err.data or {}
      local at = type(data.position) == 'number' and vim.fn.byteidx(condition, data.position) or nil
      problem = { text = client.describe(err), at = at and at >= 0 and at or nil }
    end
    if open_line_now and open_line_now.asked == asked then
      -- Somebody writes the next one already.
      if problem and open_line_now.shows(condition, problem) then
        return
      end
    elseif not is_all then
      -- What somebody has typed isn't lost: the next time it is there again.
      asked.draft = { text = condition, problem = problem }
      if err and vim.api.nvim_get_current_buf() == tab.buffer and vim.api.nvim_get_mode().mode == 'n' then
        ask(tab, vim.api.nvim_get_current_win(), {}, true)
        return
      end
    end
    if err then
      util.warn((is_all and 'the filter can\'t be taken away: ' or 'the rows can\'t be filtered: ') .. problem.text)
    end
  end)
end

--- Lets somebody write the condition of a tab. It begins with what was typed last, with the filter, or
--- with one of `others`, which Down brings otherwise.
function ask(tab, window, others, is_by_itself)
  local asked = M.asked(tab)
  local its = tab.is_arranging and tab.pending or tab.arranged or {}
  local draft = asked.draft or {}
  others = vim.list_slice(others)
  local text = draft.text or its.filter or table.remove(others, 1) or ''
  local how = {
    text = text,
    problem = draft.problem,
    is_by_itself = is_by_itself,
    earlier = vim.tbl_filter(function(other)
      return other ~= text
    end, asked.conditions),
    later = vim.tbl_filter(function(other)
      return other ~= text
    end, others),
    has_filter = its.filter ~= nil,
  }
  open_line(tab, window, how, function(typed)
    if vim.trim(typed) == '' then
      asked.draft = nil
    elseif typed ~= text then
      asked.draft = { text = typed }
      remember(asked, typed)
    end
  end, function(typed)
    tab = latest(tab)
    its = tab.is_arranging and tab.pending or tab.arranged or {}
    if tab.closed then
      util.warn('this result is closed')
    elseif vim.trim(typed) == '' and not its.filter then
      asked.draft = nil
    elseif is_possible(tab) then
      filter(tab, typed)
    else
      asked.draft = { text = typed }
    end
  end)
end

--- Opens the line with the filter that is there, or with one for the value under the cursor.
function M.filter_here()
  util.clear_message()
  local place = results().place(true)
  if not place then
    return
  end
  local tab = place.tab
  if is_plan(tab) or not is_possible(tab) then
    util.swallow()
    return
  end
  local answer, err
  if place.column then
    async.go(function()
      answer, err = client.request(
        'querent/condition',
        { result = tab.id, row = place.row - 1, column = place.column - 1 },
        { quiet = true }
      )
    end)
    -- What is typed next belongs into the line.
    util.hold(function()
      return answer ~= nil or err ~= nil
    end)
  end
  if err and err.code ~= client.NOT_FOUND then
    util.warn(client.describe(err))
    util.swallow()
    return
  end
  -- Other rows can have come just now.
  ask(latest(tab), place.window, { answer and answer.text })
end

--- Takes the filter away. The rows keep their order.
function M.all_rows()
  util.clear_message()
  local place = results().place(true)
  local tab = place and place.tab
  if not tab or is_plan(tab) or not is_possible(tab) then
    return
  end
  local its = tab.is_arranging and tab.pending or tab.arranged or {}
  M.asked(tab).draft = nil
  if not its.filter then
    util.say('these rows have no filter')
  elseif tab.is_arranging == FILTERING and not (tab.arranged and tab.arranged.filter) then
    -- All rows are still there.
    M.cancel(tab)
  else
    filter(tab, '')
  end
end

return M
