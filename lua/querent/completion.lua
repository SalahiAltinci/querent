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
local AGAIN = { 250, 750, 2000, 5000, 10000, 20000 }

--- Whether a list is or was on the screen since the last one ended, and the line in which somebody
--- has closed one: they don't want it back.
local shown, closed = false, nil

--- The place of the cursor and the text around it.
local function here()
  local cursor = vim.api.nvim_win_get_cursor(0)
  return ('%d:%d:%d:%s'):format(
    vim.api.nvim_get_current_buf(),
    cursor[1],
    cursor[2],
    vim.api.nvim_get_current_line()
  )
end

--- Whether the list on the screen has nothing chosen. The engine knows where somebody can write a
--- name of their own, such as an alias: there Enter has to stay a new line.
local is_open = false

--- Grows with each new reason to ask, so that only the last one asks again.
local round = 0
--- The text for which somebody has asked last. Neovim tells about a change after an empty answer too.
local asked

--- Asks for a list after a letter, after a dot, and after a word with a space, where most plugins
--- don't.
local function ask(time)
  if vim.fn.pumvisible() == 1 or vim.api.nvim_get_mode().mode:sub(1, 1) ~= 'i' then
    return
  end
  if closed == here() then
    return
  end
  closed = nil
  if time == 1 then
    if asked == here() then
      return
    end
    asked = here()
    round = round + 1
  end
  local mine = round
  local place = here()
  local column = vim.api.nvim_win_get_cursor(0)[2]
  local before = vim.api.nvim_get_current_line():sub(1, column)
  if before:find('[%w_."`]$') or before:find('[%w_,)]%s$') then
    vim.lsp.completion.get()
    if AGAIN[time] then
      vim.defer_fn(function()
        if mine == round and vim.fn.pumvisible() == 0 and here() == place then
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

--- The widest name, kind and explanation in the list, and the user's `pumwidth` while it has
--- another one.
local widest, width_before = { 0, 0, 0 }, nil

local function restore_width()
  if width_before then
    vim.o.pumwidth, width_before = width_before, nil
  end
end

--- Called for each entry, right before Neovim shows the list.
local function convert(item)
  if item.sortText == '0000' then
    is_open = item.preselect ~= true
    vim.bo.completeopt = 'menuone,popup,' .. (is_open and 'noselect' or 'noinsert')
    widest = { 0, 0, 0 }
    restore_width()
  end
  local detail = util.one_line(item.detail or '')
  if detail == KINDS[item.kind] then
    detail = ''
  end
  local short = util.shorten(detail, 40)
  local kind = KINDS[item.kind] or ''
  for index, text in ipairs({ item.label, kind, short }) do
    widest[index] = math.max(widest[index], util.width(text))
  end
  local needed = widest[1] + widest[2] + widest[3] + 4
  -- Neovim opens the list at the cursor and cuts it at the edge of the screen. A list that has to be
  -- as wide as this moves to the left instead.
  if vim.fn.screencol() + needed > vim.o.columns then
    width_before = width_before or vim.o.pumwidth
    vim.o.pumwidth = math.min(needed, vim.o.columns - 2)
  end
  return { kind = kind, menu = short, info = short ~= detail and item.detail or '' }
end

--- Whether the engine would choose the first entry for what is typed now. Asks and waits, but not
--- for long. For Enter right behind a letter, before the new list is there.
local function is_chosen_by_now(client, buffer)
  local cursor = vim.api.nvim_win_get_cursor(0)
  local answer = client:request_sync('textDocument/completion', {
    textDocument = { uri = vim.uri_from_bufnr(buffer) },
    position = { line = cursor[1] - 1, character = cursor[2] },
  }, 200, buffer)
  local items = vim.tbl_get(answer or {}, 'result', 'items')
  return items ~= nil and items[1] ~= nil and items[1].preselect == true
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

--- Whether one is chosen in the list, and whether it is more than what is there already.
function M.chosen()
  if vim.fn.pumvisible() ~= 1 then
    return false, false
  end
  local list = vim.fn.complete_info({ 'selected', 'items' })
  local item = list.selected >= 0 and list.items[list.selected + 1]
  if not item then
    return false, false
  end
  local before = vim.api.nvim_get_current_line():sub(1, vim.api.nvim_win_get_cursor(0)[2])
  local word = item.word:lower()
  return true, #word > 0 and before:sub(-#word):lower() ~= word
end

local function map_keys(buffer, client)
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
    if vim.fn.pumvisible() ~= 1 then
      return jump(1, '<Tab>')
    end
    return press(M.chosen() and '<C-y>' or '<C-n><C-y>')
  end, 'Take it from the list')
  map('<S-Tab>', function()
    return vim.fn.pumvisible() == 1 and press('<C-p>') or jump(-1, '<S-Tab>')
  end, 'Go to the one before in the list')
  map('<CR>', function()
    local is_any, is_new = M.chosen()
    if vim.fn.pumvisible() == 1 and not is_any then
      local before = vim.api.nvim_get_current_line():sub(1, vim.api.nvim_win_get_cursor(0)[2])
      if before:find('[%w_"`]$') and is_chosen_by_now(client, buffer) then
        local first = vim.fn.complete_info({ 'items' }).items[1]
        local word = first and first.word:lower() or ''
        if word ~= '' and before:sub(-#word):lower() ~= word then
          return press('<C-n><C-y>')
        end
      end
    end
    if vim.fn.pumvisible() == 1 and not is_new then
      -- The word is complete, so this is the end of the line.
      return press('<C-e><CR>')
    end
    return press(is_new and '<C-y>' or '<CR>')
  end, 'Take it from the list')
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
      asked = nil
      if ready or client:is_stopped() or has_plugin() then
        return
      end
      ready = true
      if vim.fn.exists('&autocomplete') == 1 then
        -- Neovim's own would ask for other things at the same time.
        vim.bo[buffer].autocomplete = false
      end
      vim.lsp.completion.enable(true, client.id, buffer, { convert = convert })
      map_keys(buffer, client)
      vim.api.nvim_create_autocmd('TextChangedP', {
        group = group,
        buffer = buffer,
        callback = function()
          -- With the first letter it can become clear what fits. Neovim would only look at the
          -- entries that it has.
          -- Not when it has just appeared: a second list would take the place of the first, and
          -- forget what somebody has chosen in between.
          if is_open and asked ~= here() and not client:is_stopped() then
            asked = here()
            vim.lsp.completion.get()
          end
        end,
      })
      vim.api.nvim_create_autocmd('CompleteChanged', {
        group = group,
        buffer = buffer,
        callback = function()
          shown = true
        end,
      })
      vim.api.nvim_create_autocmd('CompleteDone', {
        group = group,
        buffer = buffer,
        callback = function()
          restore_width()
          if shown and vim.v.event.reason == 'cancel' then
            closed = here()
          end
          shown = false
        end,
      })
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

--- The same for a line of Querent's own, which has no language server. `read` returns its text, and
--- `send` gets that, the place of the cursor in characters, and a function for what the engine says:
--- the `items`, where the word begins as `start`, and whether the first one is `chosen`.
---
--- Returns functions for its keys: `ask`, which shows a list also where none comes by itself, and
--- `takes`, which takes the chosen one for Enter and returns whether there was one.
function M.for_line(buffer, read, send)
  --- The text and the place for which somebody has asked last, and what came back.
  local wanted, found
  --- Where no list comes by itself: somebody has taken from it there, or closed it.
  local done
  --- Whether the list on the screen has nothing chosen.
  local is_free_choice = false
  --- What the line begins with. Only what somebody types brings a list.
  local given = read()

  local function is_here()
    return vim.api.nvim_get_current_buf() == buffer and vim.api.nvim_get_mode().mode:sub(1, 1) == 'i'
  end
  local function before_cursor()
    return vim.api.nvim_get_current_line():sub(1, vim.api.nvim_win_get_cursor(0)[2]):gsub('%z', '\n')
  end
  local function start_of(answer)
    return vim.fn.byteidx((read()), answer.start)
  end

  local function show(answer)
    is_free_choice = not answer.chosen
    vim.bo[buffer].completeopt = 'menuone,popup,' .. (is_free_choice and 'noselect' or 'noinsert')
    local items = {}
    for _, item in ipairs(answer.items) do
      local detail = util.one_line(item.detail or '')
      local short = util.shorten(detail, 40)
      table.insert(items, {
        word = item.insert,
        abbr = item.label,
        kind = item.kind,
        menu = detail ~= item.kind and short or '',
        info = short ~= detail and item.detail or '',
        user_data = { wants_arguments = item.wantsArguments },
        icase = 1,
        dup = 1,
      })
    end
    vim.fn.complete(start_of(answer) + 1, items)
  end

  local function ask(is_asked_for)
    if not config.options.completion or not is_here() then
      return
    end
    local place, before = here(), before_cursor()
    local is_worth_it = before:find('[%w_."`\128-\255]$') or before:find('[%w_,)\128-\255]%s$')
    if not is_asked_for and (place == wanted or place == done or not is_worth_it) then
      return
    end
    wanted, found = place, nil
    send((read()), vim.fn.strchars((before)), function(answer)
      if wanted ~= place then
        return
      end
      util.without_null(answer or {})
      for _, item in ipairs(answer and answer.items or {}) do
        util.without_null(item)
      end
      found = answer or { items = {} }
      if #found.items > 0 and is_here() and here() == place then
        show(found)
      end
    end)
  end

  --- Puts an argument where the cursor is.
  local function open_arguments()
    local cursor = vim.api.nvim_win_get_cursor(0)
    vim.api.nvim_buf_set_text(buffer, cursor[1] - 1, cursor[2], cursor[1] - 1, cursor[2], { '()' })
    vim.api.nvim_win_set_cursor(0, { cursor[1], cursor[2] + 1 })
  end

  local function takes()
    if not config.options.completion or not is_here() or done == here() then
      return false
    end
    local is_any, is_new = M.chosen()
    if is_any and is_new then
      vim.api.nvim_feedkeys(press('<C-y>'), 'ni', false)
      return true
    elseif is_any or not before_cursor():find('[%w_"`\128-\255]$') then
      return false
    end
    -- Somebody types faster than the list comes, and means what it would choose.
    if wanted ~= here() then
      ask()
    end
    util.hold(function()
      return found ~= nil
    end, 200)
    local first = found and wanted == here() and found.chosen and found.items[1]
    local start = first and start_of(found)
    local cursor = vim.api.nvim_win_get_cursor(0)
    if not first or before_cursor():sub(start + 1):lower() == first.insert:lower() then
      return false
    end
    if vim.fn.pumvisible() == 1 then
      vim.api.nvim_feedkeys(press('<C-y>'), 'ni', false)
      return true
    end
    vim.api.nvim_buf_set_text(buffer, cursor[1] - 1, start, cursor[1] - 1, cursor[2], { first.insert })
    vim.api.nvim_win_set_cursor(0, { cursor[1], start + #first.insert })
    if first.wantsArguments then
      open_arguments()
    end
    done = here()
    return true
  end

  vim.api.nvim_create_autocmd('TextChangedI', {
    buffer = buffer,
    callback = function()
      if read() ~= given then
        given = nil
        ask()
      end
    end,
  })
  vim.api.nvim_create_autocmd('TextChangedP', {
    buffer = buffer,
    callback = function()
      -- As in `M.enable`. Whoever goes through the list changes the text too.
      if is_free_choice and vim.fn.complete_info({ 'selected' }).selected < 0 then
        ask()
      end
    end,
  })
  vim.api.nvim_create_autocmd('CompleteDone', {
    buffer = buffer,
    callback = function()
      local item = vim.v.completed_item
      local reason = vim.v.event.reason
      if reason == 'accept' and vim.tbl_get(item, 'user_data', 'wants_arguments') then
        open_arguments()
      end
      if reason == 'accept' or reason == 'cancel' then
        done = here()
      end
    end,
  })
  return { ask = ask, takes = takes }
end

return M
