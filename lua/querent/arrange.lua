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
local async = require('querent.async')
local client = require('querent.client')
local completion = require('querent.completion')
local config = require('querent.config')
local edit = require('querent.edit')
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
--- So much of a condition stays at least, where there is little room. Before it gets shorter than
--- `ENOUGH`, the order goes.
local LEAST, ENOUGH = 12, 30
local SORTING, FILTERING = 'sorting…', 'filtering…'

--- What the line says about the filter and the order. `is_short` where there is no room.
function M.parts(tab, is_short)
  local its, parts = tab.arranged or {}, {}
  if its.filter then
    table.insert(parts, WHERE .. vim.trim(util.one_line(its.filter)))
  end
  if its.order then
    local text = BY .. name_of(tab, its.order.column) .. ' ' .. grid.arrow(its.order)
    table.insert(parts, (is_short and '' or 'sorted ') .. text)
  end
  return parts
end

--- Makes the parts of a short line fit into its `room`, as far as that is possible: without the order,
--- which the header shows too, and with less of the condition.
function M.fit(parts, room)
  local where, by
  for index, part in ipairs(parts) do
    where = where or vim.startswith(part, WHERE) and index or nil
    by = by or vim.startswith(part, BY) and index or nil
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
  return tab.class == 'read' and tab.database ~= 'redis'
end

--- Whether to offer another order, which the engine makes by itself when it has all rows.
function M.can_sort(tab)
  return not tab.truncated or M.can_filter(tab)
end

--- Rows were added or deleted, and saved.
function M.adjust(tab, by)
  if tab.arranged and tab.arranged.total then
    tab.arranged.total = tab.arranged.total + by
  end
end

--- Whether the rows of an answer were asked for with another filter or order than those of `tab`.
function M.is_other(tab, wanted)
  local its = tab.arranged or {}
  wanted = wanted or {}
  local is_sorted = not vim.deep_equal(its.order, wanted.order)
  return is_sorted or its.filter ~= wanted.filter, is_sorted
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

--- Runs the statement with the filter and the order around it. Returns whether that has worked, or an
--- error. Has to be called with `async.go`. See `M.again` for the options.
local function in_database(tab, wanted, options)
  local why = from_elsewhere(tab)
  if why then
    return false, { message = why }
  end
  local err
  local function run(more)
    local its = tab
    its.is_awaited = true
    results().show_info(its)
    local ok, worked = pcall(
      require('querent.run').run,
      tab.session,
      { text = tab.sql },
      vim.tbl_extend('error', more, {
        instead = tab,
        version = tab.version,
        max_rows = (options.many or tab.many) and results().MANY or nil,
        is_automatic = options.is_automatic,
        on_error = function(problem)
          err = problem
        end,
      })
    )
    -- Whatever happens: closing the tab would cancel what runs then.
    its.is_awaited = nil
    if not ok then
      error(worked, 0)
    end
    return worked
  end
  local worked = run({ arranged = wanted })
  if err and err.code == client.OUTDATED and tab.class == 'read' and not (tab.closed or tab.gone) then
    -- The engine has no room for all results, and has thrown this one away. So it has to be read again
    -- before something can go around it.
    err = nil
    local renewed
    run({
      on_rows = function(new)
        renewed = new
      end,
    })
    if renewed then
      tab = renewed
      worked = run({ arranged = wanted })
    end
  end
  return worked, err
end

--- Runs the statement of a tab once more, with the filter and the order that it has. Has to be called
--- with `async.go`.
---
--- - `many`: as many rows as there is room for
--- - `is_automatic`: nobody has asked for it, so it asks nothing either
function M.again(tab, options)
  local _, err = in_database(tab, tab.arranged, options)
  if err then
    util.warn(client.describe(err))
  end
end

local function is_cancelled(err)
  return err.code == 'stopped' or type(err.data) == 'table' and err.data.kind == 'cancelled'
end

--- Whether the rows of a tab can be exchanged at this moment. Says so if not.
local function is_free(tab)
  -- Without the engine from before, nobody knows whether the connection is still the one that it was.
  local why = from_elsewhere(tab) or tab.gone and sessions.NOT_THERE
  if why then
    util.warn(why)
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
        tab.is_saving and 'saved' or tab.is_arranging == SORTING and 'sorted' or 'filtered',
        key and (' %s cancels that'):format(key) or ''
      )
    )
    return false
  end
  return true
end

--- Gives the rows of a tab another order with `is_sort`, or another filter. The same filter once more
--- asks the database again, whose rows can be others by now. Calls `done` at the end: whether it has
--- worked, and if not, maybe with an error. Without one, the user knows already why the rows are still
--- the same.
local function apply(tab, wanted, is_sort, done)
  local is_done, is_held, worked, err = false, true, false, nil
  local function work()
    local choice = edit.decide(tab, is_sort and 'Sort the rows' or 'Filter the rows')
    if not choice or choice == 'save' and not edit.save(tab) then
      return
    end
    -- Saving can have read the rows again.
    tab = latest(tab)
    if tab.closed then
      return
    end
    -- The changes go when the rows come that take their place, but only those that were there when
    -- the user gave them up.
    tab.may_go = choice == 'discard' and tab.decided or nil
    tab.is_arranging = is_sort and SORTING or FILTERING
    results().show_info(tab)
    local ok, why = xpcall(function()
      if is_sort then
        worked, err = in_engine(tab, wanted)
      end
      if not is_sort or err and (err.code == client.REFUSED or err.code == client.NOT_FOUND) then
        worked, err = in_database(tab, wanted, {})
      end
    end, debug.traceback)
    -- Whatever happens, the rows can be sorted and filtered again.
    tab.is_arranging, tab.may_go = nil, nil
    results().show_info(tab)
    if not ok then
      error(why, 0)
    end
  end
  local function finish()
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
  -- A question needs its keys.
  local _, is_interrupted = util.hold(function()
    return is_done or asks
  end, M.HOLD)
  is_held = false
  if is_done then
    finish()
  elseif is_interrupted then
    sessions.cancel(tab.session)
  end
end

-- Sorting

--- Sorts by a column: up, then down, then as the rows were.
function M.sort(tab, column)
  util.clear_message()
  if not is_free(tab) then
    return
  end
  local its = tab.arranged or {}
  local before = its.order and its.order.column == column and its.order or nil
  local order = { column = column, descending = before ~= nil }
  if before and before.descending then
    order = nil
  end
  apply(tab, { filter = its.filter, order = order, total = its.total }, true, function(_, err)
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
local HINTS = {
  'Enter filters, an empty line shows all rows, Esc leaves ',
  'Enter filters, empty shows all, Esc leaves ',
  'Enter filters, Esc leaves ',
}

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

--- Opens the line over the first one of a window with rows. `problem` is an error of this very text.
--- Calls `done` with what is typed, or with nothing.
local function open_line(tab, window, text, problem, done)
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
  vim.wo[line].statuscolumn = ('%%#%s# %s%%*'):format(tab.production and 'QuerentProduction' or 'QuerentTitle', WHERE)
  -- A line break is a zero byte here, which no condition can have.
  vim.wo[line].conceallevel = 2
  vim.wo[line].concealcursor = 'nivc'
  vim.fn.matchadd('Conceal', '\\%x00', 10, -1, { conceal = '↵', window = line })

  local finished, over = false, nil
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
      or config.options.hints and vim.iter(HINTS):find(function(its)
        return util.width(its) <= room
      end)
    if hint then
      vim.api.nvim_buf_set_extmark(input, marks, 0, 0, {
        virt_text = { { hint, has_dropped and 'QuerentWarning' or 'QuerentDim' } },
        virt_text_pos = 'right_align',
      })
    end
  end

  local function finish(answer)
    if finished then
      return
    end
    finished = true
    open_input = nil
    forget_problem()
    pcall(vim.api.nvim_win_close, line, true)
    typing.back(before, function()
      done(answer)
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
    client.send('querent/completeCondition', { result = tab.id, text = now, position = position }, {}, answer)
  end)

  map({ '<CR>' }, function()
    if list.takes() then
      return
    end
    -- The word `where` is there already.
    finish((typed():gsub('^%s*[wW][hH][eE][rR][eE]%f[^%w_]%s*', '')))
  end)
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
  map({ '<LeftMouse>', '<2-LeftMouse>' }, function()
    local mouse = vim.fn.getmousepos()
    if mouse.winid == line then
      vim.api.nvim_win_set_cursor(line, { 1, math.max(0, mouse.column - 1) })
    end
  end)
  -- A click anywhere else would leave the line, and what is typed next would be keys of the table.
  map({ '<LeftRelease>', '<2-LeftRelease>', '<LeftDrag>', '<RightMouse>', '<MiddleMouse>' }, function() end)

  local last = text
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
  if problem then
    -- Nobody has pressed a key for this line. What is typed just now was meant for the rows.
    util.swallow(function()
      if not finished and not has_dropped then
        has_dropped = true
        draw()
      end
    end)
  end
end

--- Lets somebody write the condition of a tab, beginning with `text`.
local function ask(tab, window, text, problem)
  open_line(tab, window, text, problem, function(typed)
    if not typed then
      return
    end
    tab = latest(tab)
    local its = tab.arranged or {}
    if tab.closed then
      util.warn('this result is closed')
      return
    elseif vim.trim(typed) == '' and not its.filter then
      return
    elseif not is_free(tab) then
      tab.draft = { text = typed }
      return
    end
    local total = its.total
    if not its.filter then
      total = not tab.truncated and tab.count or nil
    end
    local wanted = { filter = vim.trim(typed) ~= '' and typed or nil, order = its.order, total = total }
    apply(tab, wanted, false, function(has_worked, err)
      if has_worked then
        return
      end
      tab = latest(tab)
      local its_problem
      if err then
        local data = type(err.data) == 'table' and err.data or {}
        local at = type(data.position) == 'number' and vim.fn.byteidx(typed, data.position) or nil
        its_problem = { text = client.describe(err), at = at and at >= 0 and at or nil }
      end
      if err and vim.api.nvim_get_current_buf() == tab.buffer and vim.api.nvim_get_mode().mode == 'n' then
        ask(tab, vim.api.nvim_get_current_win(), typed, its_problem)
        return
      end
      -- What somebody has typed isn't lost: the next time it is there again.
      tab.draft = { text = typed, problem = its_problem }
      if err then
        util.warn('the rows can\'t be filtered: ' .. its_problem.text)
      end
    end)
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
  if not is_free(tab) then
    util.swallow()
    return
  end
  local draft, filter = tab.draft, tab.arranged and tab.arranged.filter
  if draft or filter then
    tab.draft = nil
    ask(tab, place.window, draft and draft.text or filter, draft and draft.problem)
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
  ask(tab, place.window, answer and answer.text or '')
end

return M
