--- Completion while typing, for those who have no plugin for it.
local config = require('querent.config')
local util = require('querent.util')

local M = {}

local function has_plugin()
  for _, name in ipairs({ 'blink.cmp', 'cmp', 'mini.completion', 'coq' }) do
    if package.loaded[name] then
      return true
    end
  end
  return false
end

--- After how many milliseconds to ask again when there was no list. The first time in a database
--- the engine is still reading its tables, and somebody who types fast has stopped before that.
local AGAIN = { 250, 750, 2000, 5000 }

--- Asks for a list after a letter and after a word with a space, where most plugins don't.
local function ask(time)
  if vim.fn.pumvisible() == 1 or vim.api.nvim_get_mode().mode:sub(1, 1) ~= 'i' then
    return
  end
  local buffer, tick = vim.api.nvim_get_current_buf(), vim.b.changedtick
  local column = vim.api.nvim_win_get_cursor(0)[2]
  local before = vim.api.nvim_get_current_line():sub(1, column)
  if before:find('[%w_]$') or before:find('[%w_,)]%s$') then
    vim.lsp.completion.get()
    if AGAIN[time] then
      vim.defer_fn(function()
        local is_same = vim.api.nvim_get_current_buf() == buffer
          and vim.b.changedtick == tick
          and vim.api.nvim_win_get_cursor(0)[2] == column
        if is_same and vim.fn.complete_info({ 'mode' }).mode == '' then
          ask(time + 1)
        end
      end, AGAIN[time])
    end
  end
end

--- The engine has to use the words of the protocol, which knows no tables.
local KINDS = {
  [3] = 'function',
  [5] = 'column',
  [6] = 'alias',
  [8] = 'view',
  [9] = 'schema',
  [14] = 'keyword',
  [18] = 'condition',
  [22] = 'table',
  [25] = 'type',
}

local function convert(item)
  local detail = util.one_line(item.detail or '')
  if detail == KINDS[item.kind] then
    detail = ''
  end
  local short = util.shorten(detail, 40)
  return { kind = KINDS[item.kind], menu = short, info = short ~= detail and item.detail or '' }
end

local function is_free(buffer, key)
  local mapping = vim.api.nvim_buf_call(buffer, function()
    return vim.fn.maparg(key, 'i', false, true)
  end)
  return vim.tbl_isempty(mapping) or (mapping.desc or ''):find('vim.snippet') ~= nil
end

local function press(key)
  return vim.api.nvim_replace_termcodes(key, true, false, true)
end

local function map_keys(buffer)
  local function map(key, work, text)
    if is_free(buffer, key) then
      vim.keymap.set('i', key, work, {
        buffer = buffer,
        expr = true,
        replace_keycodes = false,
        desc = 'Querent: ' .. text,
      })
    end
  end
  local function jump(by, key)
    -- As Neovim's own mapping, which this one covers.
    if vim.snippet.active({ direction = by }) then
      return press(('<Cmd>lua vim.snippet.jump(%d)<CR>'):format(by))
    end
    return press(key)
  end
  map('<Tab>', function()
    return vim.fn.pumvisible() == 1 and press('<C-n>') or jump(1, '<Tab>')
  end, 'the next one in the list')
  map('<S-Tab>', function()
    return vim.fn.pumvisible() == 1 and press('<C-p>') or jump(-1, '<S-Tab>')
  end, 'the one before in the list')
  map('<CR>', function()
    local chosen = vim.fn.pumvisible() == 1 and vim.fn.complete_info({ 'selected' }).selected >= 0
    return press(chosen and '<C-y>' or '<CR>')
  end, 'take it from the list')
end

local group = vim.api.nvim_create_augroup('querent.completion', {})

--- Sets up a buffer. A plugin can be loaded as late as with the first insert mode, so the
--- decision falls then.
function M.enable(buffer, client)
  local offered = client.server_capabilities.completionProvider
  if offered and not vim.list_contains(offered.triggerCharacters or {}, ' ') then
    -- The engine names only the dot, because a space is not worth asking for in every editor. A
    -- plugin that looks at this asks behind a join too.
    offered.triggerCharacters = { '.', ' ' }
  end
  vim.api.nvim_clear_autocmds({ group = group, buffer = buffer })
  if not config.options.completion then
    return
  end
  local ready = false
  vim.api.nvim_create_autocmd('InsertEnter', {
    group = group,
    buffer = buffer,
    callback = function()
      if ready or client:is_stopped() or has_plugin() then
        return
      end
      ready = true
      vim.bo[buffer].completeopt = 'menuone,noselect,popup'
      if vim.fn.exists('&autocomplete') == 1 then
        -- Neovim's own would ask for other things at the same time.
        vim.bo[buffer].autocomplete = false
      end
      vim.lsp.completion.enable(true, client.id, buffer, { convert = convert })
      map_keys(buffer)
      vim.api.nvim_create_autocmd('TextChangedI', {
        group = group,
        buffer = buffer,
        callback = function()
          ask(1)
        end,
      })
      -- Somebody may have typed before the engine was there.
      ask(1)
    end,
  })
  if vim.api.nvim_get_current_buf() == buffer and vim.fn.mode() == 'i' then
    vim.api.nvim_exec_autocmds('InsertEnter', { group = group, buffer = buffer })
  end
end

function M.disable(buffer)
  vim.api.nvim_clear_autocmds({ group = group, buffer = buffer })
end

return M
