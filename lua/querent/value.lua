--- One whole value in a window of its own.
local float = require('querent.float')
local util = require('querent.util')

local M = {}

--- Over this, formatting would take too long to go unnoticed.
local LONGEST = 1000000

--- Puts each part of a JSON text on a line of its own. Works on the text, so that no digit, key
--- or order gets lost. Returns nothing if it isn't JSON.
function M.format_json(text)
  if #text > LONGEST or not text:find('^%s*[%[{]') or not pcall(vim.json.decode, text) then
    return nil
  end
  local parts, depth, at = {}, 0, 1
  local function new_line()
    table.insert(parts, '\n' .. ('  '):rep(depth))
  end
  while true do
    at = text:find('%S', at)
    if not at then
      break
    end
    local char = text:sub(at, at)
    if char == '"' then
      local last = at + 1
      while true do
        local found = text:find('["\\]', last)
        if text:sub(found, found) == '"' then
          last = found
          break
        end
        last = found + 2
      end
      table.insert(parts, text:sub(at, last))
      at = last + 1
    elseif char == '{' or char == '[' then
      local close = text:match('^%s*([%]}])', at + 1)
      if close then
        table.insert(parts, char .. close)
        at = text:find(close, at + 1, true) + 1
      else
        table.insert(parts, char)
        depth = depth + 1
        new_line()
        at = at + 1
      end
    elseif char == '}' or char == ']' then
      depth = depth - 1
      new_line()
      table.insert(parts, char)
      at = at + 1
    elseif char == ',' then
      table.insert(parts, ',')
      new_line()
      at = at + 1
    elseif char == ':' then
      table.insert(parts, ': ')
      at = at + 1
    else
      local last = text:find('[%s,%]}]', at) or #text + 1
      table.insert(parts, text:sub(at, last - 1))
      at = last
    end
  end
  return table.concat(parts)
end

--- - `title`
--- - `kind`: of the column
--- - `length`: how many characters there would be, if the end is missing
--- - `edit`: changes the value instead, if that is possible. Gets options for `edit.change`
--- - `save`: saves the changes of the result
function M.show(value, options)
  local footer = options.edit and 'q closes, i changes it' or 'q closes'
  local function show(what)
    local window, buffer = float.show(vim.tbl_extend('keep', what, { title = options.title, footer = footer }))
    for key, how in pairs(options.edit and { i = {}, e = {}, a = { at = 'end' }, A = { at = 'end' }, s = { is_empty = true } } or {}) do
      vim.keymap.set('n', key, function()
        vim.api.nvim_win_close(window, true)
        options.edit(how)
      end, { buffer = buffer, nowait = true, desc = 'Change this value' })
    end
    if options.edit then
      require('querent.keys').explain_c(buffer)
    end
    if options.save then
      -- So that `:w` means the same here as in the table.
      vim.bo[buffer].buftype = 'acwrite'
      pcall(vim.api.nvim_buf_set_name, buffer, ('querent://whole/%d'):format(buffer))
      vim.bo[buffer].modified = false
      vim.api.nvim_create_autocmd('BufWriteCmd', {
        buffer = buffer,
        callback = vim.schedule_wrap(function()
          pcall(vim.api.nvim_win_close, window, true)
          options.save()
        end),
      })
    end
  end
  if value == vim.NIL then
    show({ lines = { 'null: there is no value' }, marks = { { { 0, 4, 'QuerentNull' } } } })
    return
  end
  if value == '' then
    show({ lines = { 'An empty text' }, marks = { { { 0, 13, 'QuerentDim' } } } })
    return
  end
  local is_json = options.kind == 'json' or options.kind == 'text' or options.kind == 'other'
  local formatted = is_json and M.format_json(value)
  footer = footer .. ', y copies a selection'
  if options.length then
    footer = ('Only the beginning: it has %s characters'):format(util.count(options.length))
  end
  show({
    lines = vim.split((formatted or value):gsub('\r\n', '\n'), '\n'),
    syntax = formatted and 'json' or nil,
  })
end

return M
