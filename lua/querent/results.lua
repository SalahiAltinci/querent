--- The window with results: a tab for each, with rows that are read as they come into view.
---
--- A buffer has a line for every row from the beginning, so jumping and scrolling work as in any
--- file. Only the lines around the visible ones have text in a large result.
local async = require('querent.async')
local bar = require('querent.bar')
local client = require('querent.client')
local config = require('querent.config')
local events = require('querent.events')
local float = require('querent.float')
local grid = require('querent.grid')
local keys = require('querent.keys')
local picker = require('querent.picker')
local util = require('querent.util')

local M = {}

--- Lines before the first row: what the result is, and the names of the columns.
local TOP = 2
--- Rows that are read and drawn at a time.
local CHUNK = 200
--- Results up to this size are read completely in the background, so that `/` finds everything.
local SMALL = 5000
--- Chunks of one result that stay in memory.
local MOST_CHUNKS = 100
--- Lines without text that are added at a time.
local LINES = 50000
--- The engine keeps the last 20 results of a session.
local MOST_TABS = 10
local MOST_KEPT = 9
--- For `more`. The engine stops at 64 MB before that, if rows are not very short.
local MANY = 1000000

local decorations = vim.api.nvim_create_namespace('querent.results')

--- By the number of their buffer.
local by_buffer = {}
local numbers = 0
--- The second, small window over the top of a results window that is scrolled, by that window.
local sticky = {}

local visible, stick

function M.tab_of(buffer)
  return by_buffer[buffer]
end

--- The window with results in this tab page.
function M.window()
  for _, window in ipairs(vim.api.nvim_tabpage_list_wins(0)) do
    if util.role(window) == 'results' then
      return window
    end
  end
end

--- A few words for a statement. What it reads from says more than `select`.
local function title(sql)
  local text = sql:gsub('%-%-[^\n]*', ' '):gsub('/%*.-%*/', ' ')
  text = vim.trim((text:gsub('%s+', ' ')))
  local lower = text:lower()
  local first = lower:match('^%a+') or ''
  local from = lower:match('^.-%f[%w]from%f[%W]%s+()')
  if (first == 'select' or first == 'with') and from then
    text = text:sub(from)
  elseif first == 'insert' then
    text = text:gsub('^%a+%s+[iI][nN][tT][oO]%s+([^%s(]+).*', 'insert %1')
  elseif first == 'delete' then
    text = text:gsub('^%a+%s+[fF][rR][oO][mM]%s+', 'delete ')
  end
  return util.shorten(text, 24)
end

-- Text of the lines

local function info(tab)
  local parts = {}
  if tab.kind == 'error' then
    table.insert(parts, tab.cancelled and 'cancelled' or 'failed')
  elseif tab.kind == 'rows' then
    if tab.truncated then
      local key = tab.class == 'read' and not tab.many and keys.first('results', 'more')
      table.insert(
        parts,
        ('first %s, there are more%s'):format(
          util.many(tab.count, 'row'),
          key and (' (%s gets them)'):format(key) or tab.many and ', for which there is no room' or ''
        )
      )
    else
      table.insert(parts, util.many(tab.count, 'row'))
    end
    if tab.affected and tab.class ~= 'read' then
      table.insert(parts, util.many(tab.affected, 'row') .. ' changed')
    end
  elseif tab.affected then
    table.insert(parts, util.many(tab.affected, 'row') .. ' changed')
  else
    table.insert(parts, 'done')
  end
  if tab.elapsed then
    table.insert(parts, util.duration(tab.elapsed))
  end
  if tab.of then
    table.insert(parts, ('statement %d of %d'):format(tab.of[1], tab.of[2]))
  end
  if #tab.notices > 0 then
    -- They are on the screen already if there are no rows.
    local key = tab.kind == 'rows' and keys.first('results', 'messages')
    table.insert(
      parts,
      util.many(#tab.notices, 'message') .. (key and (' (%s)'):format(key) or '')
    )
  end
  if tab.reconnected then
    table.insert(parts, 'connected again, in a new session')
  end
  local connections = require('querent.connections')
  local production = connections.is_production(tab.connection)
  local name = (production and ' PRODUCTION %s ' or ' %s '):format(tab.connection)
  local text = name .. ' ' .. table.concat(parts, ' · ')
  tab.info = {
    { 0, #name, production and 'QuerentProduction' or 'QuerentConnection' },
    { #name, #text, tab.kind == 'error' and 'QuerentError' or 'QuerentInfo' },
  }
  if config.options.hints then
    local hints = {}
    for _, hint in ipairs(
      tab.kind == 'rows' and { { 'open', 'whole value' }, { 'copy', 'copy' }, { 'help', 'keys' } }
        or { { 'help', 'keys' } }
    ) do
      local key = keys.first('results', hint[1])
      if key then
        table.insert(hints, key .. ' ' .. hint[2])
      end
    end
    local start = #text
    text = text .. '    ' .. table.concat(hints, '  ')
    table.insert(tab.info, { start, #text, 'QuerentDim' })
  end
  return text
end

local function notice_lines(notices)
  local lines = {}
  for _, notice in ipairs(notices) do
    vim.list_extend(lines, vim.split(('%s: %s'):format(notice.severity, notice.message), '\n'))
    for _, more in ipairs({ { 'Detail', notice.detail }, { 'Hint', notice.hint } }) do
      if more[2] and more[2] ~= vim.NIL then
        vim.list_extend(lines, vim.split(('  %s: %s'):format(more[1], more[2]), '\n'))
      end
    end
  end
  return lines
end

-- Rows

--- Writes the rows of a chunk into their lines.
local function draw(tab, index)
  local rows = tab.chunks[index]
  if not rows or not vim.api.nvim_buf_is_valid(tab.buffer) then
    return
  end
  if grid.fit(tab.grid, rows) then
    tab.version = tab.version + 1
    util.set_lines(tab.buffer, 1, 2, { grid.header(tab.grid) })
    for _, window in ipairs(vim.fn.win_findbuf(tab.buffer)) do
      stick(window)
    end
  end
  local lines = {}
  local first = (index - 1) * CHUNK
  for number, row in ipairs(rows) do
    lines[number], tab.marks[first + number] = grid.line(tab.grid, row)
  end
  util.set_lines(tab.buffer, TOP + first, TOP + first + #rows, lines)
  tab.drawn[index] = tab.version
end

--- Forgets the chunks that are farthest away from `index`.
local function forget_far(tab, index)
  local loaded = vim.tbl_keys(tab.chunks)
  if #loaded <= MOST_CHUNKS then
    return
  end
  table.sort(loaded, function(one, other)
    return math.abs(one - index) > math.abs(other - index)
  end)
  for number = 1, #loaded - MOST_CHUNKS do
    local far = loaded[number]
    local first, blank = (far - 1) * CHUNK, {}
    for row = 1, #tab.chunks[far] do
      blank[row] = ''
      tab.marks[first + row] = nil
    end
    util.set_lines(tab.buffer, TOP + first, TOP + first + #blank, blank)
    tab.chunks[far], tab.drawn[far] = nil, nil
  end
end

--- Reads the rows of a chunk that aren't here yet. Has to be called with `async.go`.
local function load(tab, index)
  if tab.chunks[index] or tab.loading[index] or tab.gone then
    return
  end
  tab.loading[index] = true
  local first = (index - 1) * CHUNK
  local wanted = math.min(CHUNK, tab.count - first)
  local rows = {}
  while #rows < wanted do
    -- Large rows come in smaller portions.
    local answer, err = client.request('querent/rows', {
      result = tab.id,
      offset = first + #rows,
      limit = wanted - #rows,
    }, { quiet = true })
    if not answer or #answer.rows == 0 then
      tab.loading[index] = nil
      if not tab.gone and not tab.closed then
        tab.gone = true
        util.warn('the other rows can\'t be read: ' .. (err and err.message or 'there are none'))
      end
      return
    end
    vim.list_extend(rows, answer.rows)
  end
  tab.loading[index] = nil
  if not tab.closed then
    tab.chunks[index] = rows
  end
end

--- Brings the lines up to date that are on the screen, and those right above and below.
function visible(tab)
  if tab.kind ~= 'rows' or tab.count == 0 or tab.closed then
    return
  end
  for _, window in ipairs(vim.fn.win_findbuf(tab.buffer)) do
    local place = vim.fn.getwininfo(window)[1]
    local first = math.max(1, place.topline - TOP - 40)
    local last = math.min(tab.count, place.botline - TOP + 40)
    local from, to = math.floor((first - 1) / CHUNK) + 1, math.floor((math.max(last, 1) - 1) / CHUNK) + 1
    for index = from, to do
      if tab.chunks[index] then
        if tab.drawn[index] ~= tab.version then
          draw(tab, index)
        end
      elseif not tab.loading[index] then
        async.go(function()
          load(tab, index)
          if tab.chunks[index] then
            draw(tab, index)
            forget_far(tab, index)
            visible(tab)
          end
        end)
      end
    end
  end
end

--- Reads and draws what isn't on the screen, a little at a time.
local function complete(tab)
  if tab.completing then
    return
  end
  tab.completing = true
  async.go(function()
    local last = math.ceil(tab.count / CHUNK)
    local again = true
    while again and not tab.closed do
      again = false
      for index = 1, last do
        if tab.closed then
          break
        end
        if not tab.chunks[index] and tab.count <= SMALL and not tab.gone then
          load(tab, index)
          again = true
        end
        if tab.chunks[index] and tab.drawn[index] ~= tab.version then
          draw(tab, index)
          again = true
          async.sleep(1)
        end
      end
    end
    tab.completing = false
  end)
end

--- The rows, for whoever has to read them again.
local function row_at(tab, number)
  local chunk = tab.chunks[math.floor((number - 1) / CHUNK) + 1]
  return chunk and chunk[(number - 1) % CHUNK + 1]
end

-- What stays at the top

local function close_sticky(window)
  local over = sticky[window]
  sticky[window] = nil
  if over then
    pcall(vim.api.nvim_win_close, over.window, true)
    pcall(vim.api.nvim_buf_delete, over.buffer, { force = true })
  end
end

--- Shows the first two lines over a window in which they have scrolled away.
function stick(window)
  local tab = vim.api.nvim_win_is_valid(window) and by_buffer[vim.api.nvim_win_get_buf(window)]
  local place = tab and tab.kind == 'rows' and vim.fn.getwininfo(window)[1]
  if not place or (place.topline == 1 and place.leftcol == 0) or place.height < TOP + 2 then
    close_sticky(window)
    return
  end
  local width = vim.api.nvim_win_get_width(window)
  local over = sticky[window]
  if over and not vim.api.nvim_win_is_valid(over.window) then
    close_sticky(window)
    over = nil
  end
  local where = {
    relative = 'win',
    win = window,
    row = 0,
    col = 0,
    width = width,
    height = TOP,
    focusable = false,
    style = 'minimal',
    border = 'none',
    zindex = 20,
  }
  if not over then
    local buffer = vim.api.nvim_create_buf(false, true)
    over = { buffer = buffer }
    sticky[window] = over
    over.window = vim.api.nvim_open_win(buffer, false, vim.tbl_extend('force', where, { noautocmd = true }))
    vim.wo[over.window].winhighlight = 'NormalFloat:Normal'
    vim.wo[over.window].wrap = false
  elseif over.width ~= width then
    vim.api.nvim_win_set_config(over.window, where)
  end
  over.width = width
  local top = vim.api.nvim_buf_get_lines(tab.buffer, 0, TOP, false)
  local names = grid.slice(top[2], place.leftcol, width)
  names = names .. (' '):rep(width - util.width(names))
  vim.api.nvim_buf_set_lines(over.buffer, 0, -1, false, { top[1], names })
  vim.api.nvim_buf_clear_namespace(over.buffer, decorations, 0, -1)
  local marks = { tab.info, { { 0, #names, 'QuerentHeader' } } }
  for line, parts in ipairs(marks) do
    for _, part in ipairs(parts) do
      vim.api.nvim_buf_set_extmark(over.buffer, decorations, line - 1, part[1], {
        end_col = part[2],
        hl_group = part[3],
      })
    end
  end
end

local function paint(_, _, buffer, row)
  local tab = by_buffer[buffer]
  if not tab then
    return
  end
  local function mark(from, to, group)
    vim.api.nvim_buf_set_extmark(buffer, decorations, row, from, {
      end_col = to,
      hl_group = group,
      ephemeral = true,
      strict = false,
    })
  end
  if row == 0 then
    for _, part in ipairs(tab.info or {}) do
      mark(part[1], part[2], part[3])
    end
  elseif tab.kind ~= 'rows' then
    if tab.error_lines and row <= tab.error_lines then
      mark(0, #vim.api.nvim_buf_get_lines(buffer, row, row + 1, false)[1], 'QuerentError')
    end
  elseif row == 1 then
    mark(0, #vim.api.nvim_buf_get_lines(buffer, 1, 2, false)[1], 'QuerentHeader')
  else
    local line = vim.api.nvim_buf_get_lines(buffer, row, row + 1, false)[1] or ''
    local at = 1
    while true do
      local from, to = line:find('│', at, true)
      if not from then
        break
      end
      mark(from - 1, to, 'QuerentLine')
      at = to + 1
    end
    for _, part in ipairs(tab.marks[row - TOP + 1] or {}) do
      mark(part[1], part[2], part[3])
    end
  end
end

vim.api.nvim_set_decoration_provider(decorations, {
  on_win = function(_, _, buffer)
    return by_buffer[buffer] ~= nil
  end,
  on_line = paint,
})

-- Tabs

local function release(tab)
  if tab.closed then
    return
  end
  tab.closed = true
  if tab.id and not tab.gone and client.is_running() then
    client.send('querent/release', { result = tab.id }, {}, function() end)
  end
  by_buffer[tab.buffer] = nil
  if vim.api.nvim_buf_is_valid(tab.buffer) then
    vim.api.nvim_buf_delete(tab.buffer, { force = true })
  end
end

local function index_of(tab)
  for index, other in ipairs(tab.session.tabs) do
    if other == tab then
      return index
    end
  end
end

--- Shows a tab in the window, if there is one.
local function put(window, tab)
  tab.session.current = tab
  vim.api.nvim_win_set_buf(window, tab.buffer)
  local rows = tab.kind == 'rows'
  util.plain_window(window, {
    winbar = '%{%v:lua.require\'querent.bar\'.results()%}',
    wrap = not rows,
    linebreak = not rows,
    cursorline = rows,
    -- The first two lines cover those that are scrolled to the top.
    scrolloff = rows and math.max(TOP, vim.go.scrolloff) or 0,
    sidescrolloff = 0,
    winfixheight = true,
    statusline = ' ',
  })
  if rows and tab.count > 0 and vim.api.nvim_win_get_cursor(window)[1] <= TOP then
    vim.api.nvim_win_set_cursor(window, { TOP + 1, 1 })
  end
  stick(window)
  visible(tab)
end

--- Opens the window below the one with the SQL, if it isn't there yet, and shows a tab.
local function show(tab, buffer)
  local window = M.window()
  if not window then
    local above = buffer and vim.fn.bufwinid(buffer) or -1
    if above == -1 or util.is_float(above) then
      above = util.main_window()
    end
    local height = math.max(7, math.floor(vim.o.lines * 0.4))
    height = math.min(height, math.max(3, vim.api.nvim_win_get_height(above) - 4))
    window = vim.api.nvim_open_win(tab.buffer, false, { split = 'below', win = above, height = height })
    vim.w[window].querent = 'results'
  end
  put(window, tab)
end

--- Makes room for a new tab: a tab without rows goes with the next run, and of the others the
--- oldest ones that nobody has kept.
local function make_room(session)
  local gone = {}
  local others = 0
  for index = #session.tabs, 1, -1 do
    local tab = session.tabs[index]
    if not tab.kept then
      if tab.kind == 'rows' then
        others = others + 1
      end
      if tab.kind ~= 'rows' or others >= MOST_TABS then
        table.insert(gone, table.remove(session.tabs, index))
      end
    end
  end
  return gone
end

local function add(tab, buffer)
  local session = tab.session
  numbers = numbers + 1
  tab.number = numbers
  tab.buffer = util.scratch('querent://result/' .. numbers, 'querent-results')
  by_buffer[tab.buffer] = tab
  local gone = make_room(session)
  table.insert(session.tabs, tab)
  session.current = tab
  local function pick_cell(by)
    return function()
      M.move_cell(by)
    end
  end
  keys.map(tab.buffer, 'results', {
    open = M.open_value,
    copy = {
      n = function()
        M.copy()
      end,
      x = function()
        local from, to = vim.fn.line('v'), vim.fn.line('.')
        vim.api.nvim_feedkeys(vim.keycode('<Esc>'), 'nx', false)
        M.copy(nil, math.min(from, to), math.max(from, to))
      end,
    },
    copy_cell = M.copy_cell,
    copy_row = M.copy_row,
    next_cell = pick_cell(1),
    previous_cell = pick_cell(-1),
    next = function()
      M.step(vim.v.count1)
    end,
    previous = function()
      M.step(-vim.v.count1)
    end,
    tabs = function()
      M.pick(vim.v.count)
    end,
    keep = M.keep,
    close = M.close,
    more = M.more,
    messages = M.messages,
    cancel = function()
      require('querent.session').cancel(session)
    end,
    hide = M.hide,
    help = function()
      keys.help('results')
    end,
  })
  return function()
    show(tab, buffer)
    -- Only now, because closing a buffer that is on the screen would close its window.
    for _, old in ipairs(gone) do
      release(old)
    end
    bar.redraw()
  end
end

--- Adds and shows the answer to a statement.
---
--- - `of`: the number of the statement in a file and how many there are
--- - `buffer`: the SQL that it comes from
--- - `many`: it has as many rows as there is room for
--- - `totals`: of all statements of a file, instead of this one
function M.add(session, statement, answer, options)
  local totals = options.totals
  local tab = {
    session = session,
    connection = session.connection,
    title = title(statement.text),
    sql = statement.text,
    class = statement.class,
    of = options.of,
    notices = answer.notices,
    elapsed = totals and totals.elapsed or answer.elapsedMs,
    affected = totals and totals.affected or answer.affected,
    reconnected = answer.reconnected,
    many = options.many,
    kind = answer.columns and 'rows' or 'text',
  }
  local display = add(tab, options.buffer)
  if tab.kind == 'text' then
    local lines = { info(tab), '' }
    if session.transaction == 'open' then
      tab.advice = #lines
      table.insert(lines, ' The transaction is open. `:Querent commit` keeps the changes, `:Querent rollback` undoes them.')
      table.insert(lines, '')
    end
    for _, line in ipairs(notice_lines(tab.notices)) do
      table.insert(lines, ' ' .. line)
    end
    util.set_lines(tab.buffer, 0, -1, lines)
    display()
    return tab
  end
  local room = M.window() and vim.api.nvim_win_get_width(M.window()) or vim.o.columns
  for _, column in ipairs(answer.columns) do
    util.without_null(column)
  end
  tab.id = answer.result
  tab.count, tab.truncated = answer.rowCount, answer.truncated
  tab.grid = grid.new(answer.columns, room)
  tab.version, tab.chunks, tab.drawn, tab.loading, tab.marks = 0, {}, {}, {}, {}
  if #answer.rows == math.min(CHUNK, tab.count) then
    tab.chunks[1] = answer.rows
    grid.fit(tab.grid, answer.rows)
  end
  local first = {}
  for index = 1, math.min(tab.count, LINES) do
    first[index] = ''
  end
  if tab.count == 0 then
    first = { ' No rows.' }
  end
  util.set_lines(tab.buffer, 0, -1, vim.list_extend({ info(tab), grid.header(tab.grid) }, first))
  if tab.count > 0 then
    draw(tab, 1)
  end
  display()
  async.go(function()
    -- A million lines take a moment, also without text.
    local done = LINES
    while done < tab.count and not tab.closed do
      async.sleep(1)
      if vim.api.nvim_buf_is_valid(tab.buffer) then
        local more = {}
        for index = 1, math.min(LINES, tab.count - done) do
          more[index] = ''
        end
        util.set_lines(tab.buffer, -1, -1, more)
      end
      done = done + LINES
    end
    if not tab.closed and tab.count > 0 then
      complete(tab)
    end
  end)
  return tab
end

--- Adds and shows an error, in words and with its place in the statement.
function M.add_error(session, statement, err, options)
  local data = type(err.data) == 'table' and util.without_null(vim.deepcopy(err.data)) or {}
  local tab = {
    session = session,
    connection = session.connection,
    title = title(statement.text),
    sql = statement.text,
    class = statement.class,
    of = options.of,
    notices = data.notices or {},
    kind = 'error',
    cancelled = data.kind == 'cancelled',
    source = options.buffer,
    statement = statement,
    line = err.line,
  }
  local display = add(tab, options.buffer)
  local lines = { info(tab), '' }
  for _, line in ipairs(vim.split(err.message, '\n')) do
    table.insert(lines, ' ' .. line)
  end
  tab.error_lines = tab.cancelled and 0 or #lines - 1
  for _, part in ipairs({ { 'Detail', data.detail }, { 'Hint', data.hint }, { 'Code', data.code } }) do
    if part[2] then
      for index, line in ipairs(vim.split(part[2], '\n')) do
        table.insert(lines, (' %s%s'):format(index == 1 and part[1] .. ': ' or '  ', line))
      end
    end
  end
  if data.position and not tab.cancelled then
    -- The line of the statement with an arrow below.
    local before = vim.fn.strcharpart(statement.text, 0, data.position)
    local _, breaks = before:gsub('\n', '')
    local line = vim.split(statement.text, '\n')[breaks + 1]
    local column = util.width((before:match('[^\n]*$'):gsub('\t', ' ')))
    table.insert(lines, '')
    table.insert(lines, '   ' .. line:gsub('\t', ' '))
    table.insert(lines, '   ' .. (' '):rep(column) .. '^')
    local key = keys.first('results', 'open')
    if err.line and key then
      table.insert(lines, '')
      table.insert(lines, (' %s goes to line %d'):format(key, err.line + 1))
    end
  end
  if session.transaction == 'failed' then
    table.insert(lines, '')
    tab.advice = #lines
    table.insert(
      lines,
      ' The transaction has failed. The database accepts nothing more until `:Querent rollback`, which undoes it.'
    )
  end
  if #tab.notices > 0 then
    table.insert(lines, '')
    for _, line in ipairs(notice_lines(tab.notices)) do
      table.insert(lines, ' ' .. line)
    end
  end
  util.set_lines(tab.buffer, 0, -1, lines)
  display()
  return tab
end

--- Shows the last tab of a session again. Says so if there is none.
function M.open(session, buffer)
  local tab = session.current or session.tabs[#session.tabs]
  if tab then
    show(tab, buffer)
  else
    util.say('nothing has run here yet')
  end
end

--- Follows the user to another buffer with SQL, if the window is open.
function M.follow(session)
  local window = M.window()
  local tab = session.current
  if window and tab and vim.api.nvim_win_get_buf(window) ~= tab.buffer then
    put(window, tab)
  end
end

function M.hide()
  local window = M.window()
  if window and #vim.api.nvim_tabpage_list_wins(0) > 1 then
    vim.api.nvim_win_close(window, false)
  end
end

--- The tab on the screen, with its window.
local function current()
  local window = M.window()
  local tab = window and by_buffer[vim.api.nvim_win_get_buf(window)]
  if not tab then
    util.say('there are no results on the screen. `:Querent results` shows them')
  end
  return tab, window
end

function M.step(by)
  local tab, window = current()
  if tab then
    local list = tab.session.tabs
    put(window, list[(index_of(tab) - 1 + by) % #list + 1])
  end
end

local function by_number(number)
  for _, tab in pairs(by_buffer) do
    if tab.number == number then
      return tab
    end
  end
end

function M.show_number(number)
  local tab, window = by_number(number), M.window()
  if tab and window then
    put(window, tab)
  end
end

local function close(tab)
  local list = tab.session.tabs
  local index = index_of(tab)
  table.remove(list, index)
  local next_one = list[index] or list[index - 1]
  if tab.session.current == tab then
    tab.session.current = next_one
  end
  for _, window in ipairs(vim.fn.win_findbuf(tab.buffer)) do
    if next_one then
      put(window, next_one)
    elseif #vim.api.nvim_tabpage_list_wins(0) > 1 then
      vim.api.nvim_win_close(window, false)
    end
  end
  release(tab)
  bar.redraw()
end

function M.close_number(number)
  local tab = by_number(number)
  if tab then
    close(tab)
  end
end

function M.close()
  local tab = current()
  if tab then
    close(tab)
  end
end

--- Goes to a tab by its place, or lets the user pick one.
function M.pick(place)
  local tab, window = current()
  if not tab then
    return
  end
  local list = tab.session.tabs
  if place > 0 then
    if list[place] then
      put(window, list[place])
    end
    return
  end
  local items = {}
  for index, other in ipairs(list) do
    table.insert(items, {
      text = other.sql,
      tab = other,
      parts = {
        { ('%2d '):format(index), 'QuerentDim' },
        { other.kept and '• ' or '  ' },
        { util.shorten(util.one_line(other.sql), 60) },
        { '  ' .. (other.kind == 'rows' and util.many(other.count, 'row') or other.kind == 'error' and 'failed' or 'done'), 'QuerentDim' },
      },
    })
  end
  picker.pick({ title = 'Results', items = items, selected = index_of(tab) }, function(item)
    if item and not item.tab.closed and vim.api.nvim_win_is_valid(window) then
      put(window, item.tab)
    end
  end)
end

function M.keep()
  local tab = current()
  if not tab then
    return
  end
  local kept = 0
  for _, other in ipairs(tab.session.tabs) do
    kept = kept + (other.kept and 1 or 0)
  end
  if not tab.kept and kept >= MOST_KEPT then
    util.warn(('you keep %d results already, which is the most. Let one go first'):format(kept))
    return
  end
  tab.kept = not tab.kept
  bar.redraw()
end

-- Cells

--- The row and column under the cursor. Nothing above the first row.
local function cell_under_cursor()
  local tab, window = current()
  if not tab or tab.kind ~= 'rows' or tab.count == 0 then
    return
  end
  local line = vim.api.nvim_win_get_cursor(window)[1]
  local screen = vim.api.nvim_win_call(window, function()
    return vim.fn.virtcol('.')
  end)
  local column, start = grid.column_at(tab.grid, screen)
  return tab, line - TOP, column, start, window
end

--- Where the cursor is, in words, for the bar.
function M.position(window, tab)
  if tab.kind ~= 'rows' or tab.count == 0 then
    return ''
  end
  local row = vim.api.nvim_win_get_cursor(window)[1] - TOP
  local column = tab.grid.columns[grid.column_at(tab.grid, vim.fn.virtcol('.'))]
  return ('row %s · %s %s '):format(util.count(math.max(row, 1)), column.name, column.type)
end

function M.move_cell(by)
  local tab, row, column, _, window = cell_under_cursor()
  if not tab then
    return
  end
  local wanted = column + by
  if wanted < 1 then
    row, wanted = row - 1, #tab.grid.widths
  elseif wanted > #tab.grid.widths then
    row, wanted = row + 1, 1
  end
  if row < 1 or row > tab.count then
    return
  end
  local start = grid.start_of(tab.grid, wanted)
  local byte = vim.fn.virtcol2col(window, row + TOP, start)
  vim.api.nvim_win_set_cursor(window, { row + TOP, math.max(0, byte - 1) })
end

--- The whole value of a cell and whether its end is missing. Has to be called with `async.go`.
local function whole(tab, row, column)
  local cells = row_at(tab, row)
  if not cells then
    return nil, 'this row isn\'t here yet'
  end
  local value = cells[column]
  if type(value) == 'table' and not tab.gone then
    local answer, err =
      client.request('querent/cell', { result = tab.id, row = row - 1, column = column - 1 })
    if not answer then
      return nil, err.message
    end
    value = answer.value == nil and vim.NIL or answer.value
  end
  if type(value) == 'table' then
    return value.cut, nil, value.length
  end
  return value
end

function M.open_value()
  local tab, window = current()
  if not tab then
    return
  end
  if tab.kind == 'error' then
    M.go_to_error(tab)
    return
  end
  local row, column
  tab, row, column = cell_under_cursor()
  if not tab or row < 1 then
    return
  end
  async.go(function()
    local value, problem, length = whole(tab, row, column)
    if value == nil then
      util.warn(problem)
      return
    end
    local its = tab.grid.columns[column]
    require('querent.value').show(value, {
      title = ('%s  %s'):format(its.name, its.type),
      kind = its.kind,
      length = length,
      window = window,
    })
  end)
end

function M.go_to_error(tab)
  local window = tab.source and vim.api.nvim_buf_is_valid(tab.source) and vim.fn.bufwinid(tab.source) or -1
  if window == -1 or not tab.line then
    return
  end
  vim.api.nvim_set_current_win(window)
  local found = vim.diagnostic.get(tab.source, {
    namespace = vim.api.nvim_create_namespace('querent.problems'),
  })[1]
  local line = found and found.lnum or tab.line
  local last = vim.api.nvim_buf_line_count(tab.source)
  vim.api.nvim_win_set_cursor(window, { math.min(line + 1, last), found and found.col or 0 })
end

-- Copying

--- Puts a text where pasting finds it, in Neovim and in other programs.
local function take(text, what)
  local register = vim.v.register
  if register ~= '"' and register ~= '+' and register ~= '*' then
    vim.fn.setreg(register, text)
  else
    vim.fn.setreg('"', text)
    if vim.fn.has('clipboard') == 1 then
      vim.fn.setreg('+', text)
    end
  end
  util.say(what .. ' copied')
end

function M.copy_cell()
  local tab, row, column = cell_under_cursor()
  if not tab or row < 1 then
    return
  end
  async.go(function()
    local value, problem, length = whole(tab, row, column)
    if value == nil then
      util.warn(problem)
    elseif value == vim.NIL then
      take('', 'null, as an empty text,')
    else
      take(value, length and ('the first %s characters'):format(util.count(#value)) or 'the value')
    end
  end)
end

local FORMATS = { csv = 'CSV', json = 'JSON', insert = 'insert statements' }

--- `offset` counts from 0.
local function export(tab, format, offset, limit, without_header)
  if tab.gone then
    util.warn('the session of this result has ended. Run the statement again to copy its rows')
    return
  end
  async.go(function()
    local answer, err = client.request('querent/export', {
      result = tab.id,
      format = format,
      offset = offset,
      limit = limit,
      withoutHeader = without_header,
    })
    if not answer then
      util.warn(err.message)
      return
    end
    take(answer.text, ('%s as %s'):format(util.many(answer.rows, 'row'), FORMATS[format]))
    if answer.cut > 0 then
      util.warn(
        ('%s longer than 1,000,000 characters and lost the end'):format(
          answer.cut == 1 and '1 value was' or util.count(answer.cut) .. ' values were'
        )
      )
    end
  end)
end

function M.copy_row()
  local tab, row = cell_under_cursor()
  if tab and row >= 1 then
    export(tab, 'csv', row - 1, 1, true)
  end
end

--- Copies rows. Without a format, asks what to copy. The lines are those of a selection.
function M.copy(format, first_line, last_line)
  local tab, row = cell_under_cursor()
  if not tab then
    return
  end
  if format and not first_line then
    export(tab, format, 0, nil)
    return
  end
  local items = {}
  local function offer(what, offset, limit)
    for _, name in ipairs({ 'csv', 'json', 'insert' }) do
      table.insert(items, {
        text = what .. ' ' .. FORMATS[name],
        parts = { { what .. ' as ' }, { FORMATS[name], 'QuerentKey' } },
        run = function()
          export(tab, name, offset, limit)
        end,
      })
    end
  end
  if first_line then
    local first, last = math.max(1, first_line - TOP), math.min(tab.count, last_line - TOP)
    if last < first then
      return
    end
    if format then
      export(tab, format, first - 1, last - first + 1)
      return
    end
    offer(first == last and 'This row' or ('These %s'):format(util.many(last - first + 1, 'row')), first - 1, last - first + 1)
  else
    offer(
      (tab.truncated and 'The first ' or 'All ') .. util.many(tab.count, 'row'),
      0,
      nil
    )
    offer('This row', math.max(row, 1) - 1, 1)
  end
  picker.pick({ title = 'Copy', items = items }, function(item)
    if item then
      item.run()
    end
  end)
end

-- More

function M.more()
  local tab = current()
  if not tab then
    return
  end
  if tab.kind ~= 'rows' or not tab.truncated then
    util.say('these are all rows')
  elseif tab.class ~= 'read' then
    util.warn('this statement may change something, so it doesn\'t run again by itself')
  elseif tab.many then
    util.warn('there is no room for more. The engine keeps 64 MB of a result at most')
  else
    async.go(function()
      local statement = { text = tab.sql, class = tab.class }
      local worked = require('querent.run').run(tab.session, { statement }, { max_rows = MANY })
      if worked then
        if not tab.kept and not tab.closed then
          close(tab)
        end
      end
    end)
  end
end

function M.messages()
  local tab = current()
  if not tab then
    return
  end
  if #tab.notices == 0 then
    util.say('the database has said nothing about this statement')
    return
  end
  float.show({ title = 'What the database has said', lines = notice_lines(tab.notices) })
end

-- What happens to the window

local group = vim.api.nvim_create_augroup('querent.results', {})

local function each_window(work)
  for _, window in ipairs(vim.api.nvim_tabpage_list_wins(0)) do
    -- The work can close one of the small windows, which are in this list too.
    if vim.api.nvim_win_is_valid(window) and util.role(window) == 'results' then
      work(window, by_buffer[vim.api.nvim_win_get_buf(window)])
    end
  end
end

vim.api.nvim_create_autocmd({ 'WinScrolled', 'WinResized', 'BufWinEnter' }, {
  group = group,
  callback = function()
    each_window(function(window, tab)
      stick(window)
      if tab then
        visible(tab)
      end
    end)
    -- Neovim keeps the small windows when the one below them is closed.
    for window in pairs(sticky) do
      if not vim.api.nvim_win_is_valid(window) then
        close_sticky(window)
      end
    end
  end,
})

vim.api.nvim_create_autocmd('WinClosed', {
  group = group,
  callback = function(event)
    close_sticky(tonumber(event.match))
  end,
})

vim.api.nvim_create_autocmd('CursorMoved', {
  group = group,
  pattern = 'querent://result/*',
  callback = function(event)
    local tab = by_buffer[event.buf]
    if not tab or tab.kind ~= 'rows' then
      return
    end
    local cursor = vim.api.nvim_win_get_cursor(0)
    if cursor[1] <= TOP and tab.count > 0 and vim.fn.mode() == 'n' then
      vim.api.nvim_win_set_cursor(0, { TOP + 1, cursor[2] })
    end
    bar.redraw()
  end,
})

--- Takes away all tabs of a session that ends.
function M.drop(session)
  for index = #session.tabs, 1, -1 do
    local tab = session.tabs[index]
    for _, window in ipairs(vim.fn.win_findbuf(tab.buffer)) do
      if #vim.api.nvim_tabpage_list_wins(0) > 1 then
        vim.api.nvim_win_close(window, true)
      end
    end
    release(tab)
  end
  session.tabs, session.current = {}, nil
end

events.on('sessions', function()
  -- What to do about a transaction is of no use after its end.
  for _, tab in pairs(by_buffer) do
    if tab.advice and tab.session.transaction == 'idle' then
      util.set_lines(tab.buffer, tab.advice, tab.advice + 1, { ' The transaction has ended.' })
      tab.advice = nil
    end
  end
end)

events.on('connections', function()
  -- A connection may have become a production one.
  for _, tab in pairs(by_buffer) do
    if vim.api.nvim_buf_is_valid(tab.buffer) then
      util.set_lines(tab.buffer, 0, 1, { info(tab) })
    end
  end
end)

return M
