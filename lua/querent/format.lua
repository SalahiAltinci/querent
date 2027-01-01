--- Formatting SQL: the keys, `:Querent format`, `gq`, and what Neovim's own command gets from the
--- language server. All of them keep the marks of statements where they belong, and leave the text
--- alone while a statement of the file runs or asks something.
---
--- The keys and `gq` run `querent format`, which needs no engine. So they work in a file without a
--- connection too, and can say why something stayed as it is.
local config = require('querent.config')
local keys = require('querent.keys')
local program = require('querent.program')
local util = require('querent.util')

local M = {}

local METHODS = { ['textDocument/formatting'] = true, ['textDocument/rangeFormatting'] = true }

--- What `querent format` calls the database of a connection.
local DIALECTS = {
  postgres = 'postgres',
  demo = 'postgres',
  oracle = 'oracle',
  mysql = 'mysql',
  mariadb = 'mysql',
  sqlite = 'sqlite',
}

--- The `changedtick` of each buffer after its last formatting.
local formatted = {}

--- Whether the last change of a buffer was formatting, which leaves every word where it was.
function M.is_formatted(buffer)
  return formatted[buffer] == vim.api.nvim_buf_get_changedtick(buffer)
end

--- Whether a statement of this file runs, or waits for an answer. Then nothing may move under it.
local function is_running(buffer)
  local buffers = package.loaded['querent.buffers']
  local state = buffers and buffers.state[buffer]
  return state ~= nil and state.session.order ~= nil
end

local RUNNING = 'not formatted, because a statement of this file is still running'

-- Indentation

local function divisor(one, other)
  while other > 0 do
    one, other = other, one % other
  end
  return one
end

--- How the file is indented already: with tabs, or with steps of so many spaces. Nothing when it
--- doesn't say.
local function in_file(lines)
  local tabs, spaces, step, counts = 0, 0, 0, {}
  for _, line in ipairs(lines) do
    local blank, first = line:match('^([ \t]+)([^ \t])')
    -- A star begins the further lines of a comment, a column to the right.
    if blank and first ~= '*' then
      if blank:find('\t') then
        tabs = tabs + 1
      elseif #blank > 1 then
        spaces = spaces + 1
        step = divisor(#blank, step)
        counts[#blank] = (counts[#blank] or 0) + 1
      end
    end
  end
  if tabs > spaces then
    return { tabs = true }
  elseif step >= 2 and step <= 8 then
    return { width = step }
  end
  -- Some lines are aligned by hand. The most frequent step of the usual sizes then.
  local best
  for width = 2, 8 do
    if counts[width] and (not best or counts[width] > counts[best]) then
      best = width
    end
  end
  return best and { width = best }
end

--- Whether the user, or something of theirs, has set an option of this buffer. Neovim's runtime
--- doesn't count, and neither does a value that has only been copied from elsewhere.
local function is_chosen(buffer, name)
  local info = vim.api.nvim_get_option_info2(name, { buf = buffer })
  if not info.was_set then
    return false
  elseif info.last_set_sid == 0 then
    -- Typed, or copied: only what differs from the start was typed for certain.
    return vim.bo[buffer][name] ~= info.default
  elseif info.last_set_sid < 0 then
    -- A modeline, the command line or some Lua.
    return true
  end
  local script = vim.fn.getscriptinfo({ sid = info.last_set_sid })[1]
  local runtime = vim.fs.normalize(vim.env.VIMRUNTIME)
  return not (script and vim.startswith(vim.fs.normalize(script.name), runtime))
end

--- `spaces` and `width` of a step for a buffer. What the file does counts first, then what the
--- user or an `.editorconfig` has chosen, and else it is four spaces: Neovim's own tabs of eight
--- columns push SQL far to the right.
function M.indentation(buffer, lines)
  local options = vim.bo[buffer]
  local its = in_file(lines or vim.api.nvim_buf_get_lines(buffer, 0, -1, false))
  if its then
    if its.tabs then
      return { spaces = false, width = options.tabstop }
    end
    return { spaces = true, width = its.width }
  end
  local config_file = vim.b[buffer].editorconfig or {}
  local chosen = config_file.indent_style
    or config_file.indent_size
    or config_file.tab_width
    or is_chosen(buffer, 'expandtab')
    or is_chosen(buffer, 'shiftwidth')
    or is_chosen(buffer, 'tabstop')
  if not chosen then
    return { spaces = true, width = 4 }
  end
  local step = vim.api.nvim_buf_call(buffer, vim.fn.shiftwidth)
  -- A step that isn't a tab is made of spaces, as `>>` makes it.
  return { spaces = options.expandtab or step ~= options.tabstop, width = step }
end

-- Changing the text

--- Notes where the outcomes of statements and the place of an error are, and returns what puts
--- them back there once the text has other lines.
local function keep_marks(buffer)
  local marks = vim.api.nvim_create_namespace('querent.run')
  local own = vim.api.nvim_create_namespace('querent.format')
  local all = vim.api.nvim_buf_get_extmarks(buffer, marks, 0, -1, { details = true })
  local outcomes = {}
  for _, mark in ipairs(all) do
    local id, row, details = mark[1], mark[2], mark[4]
    if details.virt_text then
      -- It stands behind the last line of its statement, whose mark is the one set just before.
      local statement
      for _, other in ipairs(all) do
        if not other[4].virt_text and other[4].end_row == row and other[1] < id then
          statement = math.max(statement or 0, other[1])
        end
      end
      if statement then
        table.insert(outcomes, { id = id, statement = statement, text = details.virt_text })
      end
    end
  end
  local failed = vim.api.nvim_create_namespace('querent.problems')
  local problem = vim.diagnostic.get(buffer, { namespace = failed })[1]
  local place = problem
    and vim.api.nvim_buf_set_extmark(buffer, own, problem.lnum, problem.col, { strict = false })
  return function()
    for _, outcome in ipairs(outcomes) do
      local range = vim.api.nvim_buf_get_extmark_by_id(buffer, marks, outcome.statement, { details = true })
      if range[3] then
        vim.api.nvim_buf_set_extmark(buffer, marks, range[3].end_row, 0, {
          id = outcome.id,
          virt_text = outcome.text,
          virt_text_pos = 'eol',
          hl_mode = 'combine',
        })
      end
    end
    if place then
      local at = vim.api.nvim_buf_get_extmark_by_id(buffer, own, place, {})
      require('querent.problems').set(buffer, { line = at[1], column = at[2], message = problem.message })
      vim.api.nvim_buf_clear_namespace(buffer, own, 0, -1)
    end
  end
end

--- Changes the text as the Language Server Protocol says it, with columns in bytes or as
--- `encoding` says. One `u` takes all of it back.
local function apply(buffer, edits, encoding)
  if #edits == 0 then
    return
  end
  local typing = buffer == vim.api.nvim_get_current_buf() and vim.fn.mode():find('^[iR]')
  local function new_undo_block()
    if typing then
      -- Else `u` would take back what was typed too. See `:help undo-break`.
      vim.cmd('let &g:undolevels = &g:undolevels')
    end
  end
  new_undo_block()
  local put_back = keep_marks(buffer)
  vim.lsp.util.apply_text_edits(edits, buffer, encoding or 'utf-8')
  put_back()
  formatted[buffer] = vim.api.nvim_buf_get_changedtick(buffer)
  new_undo_block()
end

--- The kind of the database of a connection. Right after opening a file the list of connections
--- may still be on its way, so this waits a moment for it.
local function kind_of(connection)
  local connections = require('querent.connections')
  if not connections.rules(connection) and not connections.list then
    require('querent.async').go(connections.load)
    vim.wait(2000, function()
      return connections.list ~= nil
    end, 10)
  end
  local rules = connections.rules(connection)
  return rules and rules.kind
end

--- Says in one line why something is as it was. `what` is `statement`, `selection` or `file`.
local function report(left, what, is_bare, changed)
  local shown = vim.tbl_filter(function(its)
    -- A short `grant` or `commit` has nothing to lay out. Among a whole file's changes it goes
    -- without saying, else it is why nothing happens.
    return what ~= 'file' or not changed or its.kind ~= 'layout' or its.long
  end, left)
  local first = shown[1]
  if not first then
    return
  end
  -- Short, so that the reason is still there in a window of 80 columns.
  local text
  local key = keys.first('sql', 'connection')
  if what == 'statement' and #shown == 1 then
    text = 'not formatted: ' .. first.why
  elseif #shown == 1 then
    text = ('line %d kept: %s'):format(first.line, first.why)
  else
    text = ('%d kept. Line %d: %s'):format(#shown, first.line, first.why)
  end
  -- More than this would open a window over the text.
  local room = math.max(30, vim.o.columns - 39)
  -- Without a connection the file was read as PostgreSQL, which it may not be. The reason comes
  -- first, because most of the time it is a plain mistake. The hint is said as long as there is
  -- room for the whole of it, in fewer words if need be.
  if is_bare and key and (first.kind == 'mistake' or first.kind == 'unsure') then
    local stop = text:find('[.?!]$') and '' or '.'
    for _, hint in ipairs({ '`%s` picks its database', '`%s` connects' }) do
      local whole = ('%s%s %s'):format(text, stop, hint:format(key))
      if util.width(whole) <= room then
        text = whole
        break
      end
    end
  end
  util.say(util.shorten(text, room))
end

--- Formats a buffer: all of it, or what `part` says with `lines`, the first and the last from 1,
--- or with `at`, the line and byte of the cursor from 0.
local function format(buffer, part, what)
  if not vim.bo[buffer].modifiable then
    util.warn('this buffer can\'t be changed')
    return
  elseif is_running(buffer) then
    util.warn(RUNNING)
    return
  end
  local path, problem = program.find()
  if not path then
    util.warn(problem)
    return
  end
  local connection = vim.b[buffer].querent
  local kind = connection and kind_of(connection)
  if kind == 'redis' then
    util.say('Redis has no SQL to format')
    return
  end
  local dialect = kind and DIALECTS[kind]
  local lines = vim.api.nvim_buf_get_lines(buffer, 0, -1, false)
  local indent = M.indentation(buffer, lines)
  local command = { path, 'format', '--json', '--indent', tostring(indent.width) }
  local function add(...)
    vim.list_extend(command, { ... })
  end
  add('--keywords', config.options.keyword_case)
  if vim.bo[buffer].textwidth > 0 then
    add('--width', tostring(vim.bo[buffer].textwidth))
  end
  if not indent.spaces then
    add('--tabs')
  end
  if dialect then
    add('--dialect', dialect)
  end
  if part.lines then
    add('--lines', ('%d:%d'):format(part.lines[1], part.lines[2]))
  elseif part.at then
    add('--at', ('%d:%d'):format(part.at[1], part.at[2]))
  end
  local tick = vim.api.nvim_buf_get_changedtick(buffer)
  local result = vim.system(command, { stdin = table.concat(lines, '\n') .. '\n', text = true }):wait(30000)
  local ok, answer = pcall(vim.json.decode, result.stdout or '')
  if result.code ~= 0 or not ok then
    -- The first line says it. A program from before this one says how it is used instead.
    local said = vim.split(vim.trim(result.stderr or ''), '\n')[1]:gsub('^querent: ', '')
    util.warn('not formatted: ' .. (said ~= '' and said or 'the program has not answered'))
    return
  end
  -- Other things happen while it works.
  if not vim.api.nvim_buf_is_valid(buffer) or vim.api.nvim_buf_get_changedtick(buffer) ~= tick then
    util.warn('not formatted, because the text has changed meanwhile')
  elseif is_running(buffer) then
    util.warn(RUNNING)
  elseif answer.nothing then
    util.say('there is no statement here')
  else
    apply(buffer, answer.edits)
    report(answer.left, what, not connection, #answer.edits > 0)
  end
end

--- The statement at the cursor, the one that `Enter` would run.
function M.statement(buffer)
  local cursor = vim.api.nvim_win_get_cursor(0)
  format(buffer, { at = { cursor[1] - 1, cursor[2] } }, 'statement')
end

--- The statements with a line in the selection, which it leaves.
function M.selection(buffer)
  local one, other = vim.fn.line('v'), vim.fn.line('.')
  util.leave_selection()
  format(buffer, { lines = { math.min(one, other), math.max(one, other) } }, 'selection')
end

--- `:Querent format`: the whole file, or with a range these lines.
function M.command(options)
  local buffer = vim.api.nvim_get_current_buf()
  local is_sql = vim.list_contains(require('querent.buffers').FILETYPES, vim.bo[buffer].filetype)
  if vim.bo[buffer].buftype ~= '' or not (is_sql or vim.b[buffer].querent) then
    util.warn('this window has no file with SQL')
  elseif options.range > 0 then
    format(buffer, { lines = { options.line1, options.line2 } }, 'selection')
  else
    format(buffer, {}, 'file')
  end
end

--- For `formatexpr`, which `gq` calls.
function M.expr()
  -- While typing, `textwidth` breaks lines. That stays Neovim's own.
  if vim.fn.mode():find('^[iR]') then
    return 1
  end
  local lines = { vim.v.lnum, vim.v.lnum + vim.v.count - 1 }
  format(vim.api.nvim_get_current_buf(), { lines = lines }, 'selection')
  return 0
end

-- Buffers

--- What `g@` calls for the statement at the cursor, and so does `.` after it.
function M.operator()
  M.statement(vim.api.nvim_get_current_buf())
end

--- Maps the keys for formatting. A mapping of the user wins.
function M.map(buffer)
  -- Through an operator, so that `.` does it again. Ahead of whatever has been typed meanwhile.
  local function repeatable()
    vim.go.operatorfunc = "v:lua.require'querent.format'.operator"
    vim.api.nvim_feedkeys('g@l', 'ni', false)
  end
  local function here()
    M.statement(buffer)
  end
  local function selected()
    M.selection(buffer)
  end
  keys.map(buffer, 'sql', {
    format = { n = repeatable, x = selected },
    format_always = { n = repeatable, x = selected, i = here },
  }, true)
end

--- For each buffer with SQL, with a connection or without: the keys, and `gq`, unless the user
--- has chosen something else for it.
function M.attach(buffer)
  M.map(buffer)
  if vim.bo[buffer].formatexpr == '' and vim.bo[buffer].formatprg == '' and vim.go.formatprg == '' then
    vim.bo[buffer].formatexpr = "v:lua.require'querent.format'.expr()"
  end
end

-- The language server

--- The parameters and the callback of a request, for `vim.lsp.buf.format()` and whatever else
--- asks the language server to format: with what the protocol has no place for, the indentation as
--- the keys take it, and the same care for the marks and for a statement that runs. Other
--- requests come back as they are.
function M.complete(method, params, callback)
  if not METHODS[method] or type(params) ~= 'table' then
    return params, callback
  end
  local buffer = vim.uri_to_bufnr(params.textDocument.uri)
  local width = vim.bo[buffer].textwidth
  local options = vim.tbl_extend('keep', params.options, {
    textWidth = width > 0 and width or nil,
    keywordCase = config.options.keyword_case,
  })
  -- Neovim's own values mean that nobody has asked for others.
  local step = vim.api.nvim_buf_call(buffer, vim.fn.shiftwidth)
  if options.tabSize == step and options.insertSpaces == vim.bo[buffer].expandtab then
    local indent = M.indentation(buffer)
    options.tabSize, options.insertSpaces = indent.width, indent.spaces
  end
  local tick = vim.api.nvim_buf_get_changedtick(buffer)
  local function answer(err, result, ...)
    if not err and type(result) == 'table' then
      -- Applied here, and not by whoever has asked, so that the marks stay.
      if is_running(buffer) then
        util.warn(RUNNING)
      elseif vim.api.nvim_buf_is_valid(buffer) and vim.api.nvim_buf_get_changedtick(buffer) == tick then
        local client = vim.lsp.get_clients({ bufnr = buffer, name = 'querent' })[1]
        apply(buffer, result, client and client.offset_encoding)
      end
      result = {}
    end
    return callback(err, result, ...)
  end
  return vim.tbl_extend('force', params, { options = options }), answer
end

return M
