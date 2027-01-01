--- The way back from a window in which somebody types.
---
--- When insert mode ends, Neovim moves the cursor of the current window one letter to the left, and by
--- then that is the window behind. With two statements on a line, the next Enter would run the other
--- one. So every window with typing remembers the place before it opens and goes back through here.
local async = require('querent.async')
local util = require('querent.util')

local M = {}

local marks = vim.api.nvim_create_namespace('querent.typing')

local function is_inserting()
  return vim.api.nvim_get_mode().mode:find('^[iR]') ~= nil
end

--- Remembers the current window, its cursor and whether somebody types there. For `M.back`.
function M.remember()
  local window = vim.api.nvim_get_current_win()
  local buffer = vim.api.nvim_win_get_buf(window)
  local cursor = vim.api.nvim_win_get_cursor(window)
  return {
    window = window,
    buffer = buffer,
    was_typing = is_inserting(),
    cursor = cursor,
    left = vim.fn.winsaveview().leftcol,
    tick = vim.b[buffer].changedtick,
    -- The text can change meanwhile, for example when another program has written the file.
    mark = vim.api.nvim_buf_set_extmark(buffer, marks, cursor[1] - 1, cursor[2], { strict = false }),
  }
end

--- Ends insert mode. `stopinsert` alone only asks for that: until Neovim has taken over again, insert
--- mode lasts, and a `startinsert` for another window does nothing. Has to be called with `async.go`.
function M.leave()
  vim.cmd.stopinsert()
  local latest = vim.uv.hrtime() + 1e9
  while is_inserting() and vim.uv.hrtime() < latest do
    async.sleep(1)
  end
end

--- Where a place is by now, or nothing when its window shows something else.
local function find(place)
  if not vim.api.nvim_buf_is_valid(place.buffer) then
    return nil
  end
  local at = vim.api.nvim_buf_get_extmark_by_id(place.buffer, marks, place.mark, {})
  vim.api.nvim_buf_del_extmark(place.buffer, marks, place.mark)
  if not vim.api.nvim_win_is_valid(place.window) or vim.api.nvim_win_get_buf(place.window) ~= place.buffer then
    return nil
  elseif vim.b[place.buffer].changedtick == place.tick or not at[1] then
    return place.cursor
  end
  return { at[1] + 1, at[2] }
end

--- What has to happen before the next key that somebody has typed counts.
local waiting = {}

--- For the key that `M.back` puts in front of the others. Whatever has run already does nothing.
function M.go_on()
  local list = waiting
  waiting = {}
  for _, work in ipairs(list) do
    work()
  end
end

--- Goes back to a place, once the window with typing is closed. Whoever was typing there goes on with
--- that, unless `is_over`. Calls `done` when the mode is right.
---
--- Keys that are waiting already come before anything that is scheduled. So the cursor is right at
--- once: it goes one letter to the right first, and the step to the left that Neovim makes when insert
--- mode ends leads to the right place. And `done` runs in front of these keys, as a key of its own:
--- what somebody types behind `Enter` in a list is meant for what they have chosen there.
function M.back(place, done, is_over)
  if vim.api.nvim_win_is_valid(place.window) then
    vim.api.nvim_set_current_win(place.window)
  end
  local cursor = find(place)
  local goes_on = place.was_typing and not is_over
  local type_on
  local is_shifted = false
  if cursor then
    local line = vim.api.nvim_buf_get_lines(place.buffer, cursor[1] - 1, cursor[1], false)[1] or ''
    local column = cursor[2]
    if is_inserting() and not goes_on and column < #line then
      column = column + #vim.fn.strcharpart(line:sub(column + 1), 0, 1, true)
      is_shifted = true
    end
    pcall(vim.api.nvim_win_set_cursor, place.window, { cursor[1], column })
    if goes_on and not is_inserting() then
      type_on = function()
        if vim.api.nvim_get_current_win() == place.window then
          vim.cmd.startinsert({ bang = column >= #line })
        end
      end
      type_on()
    end
  end
  local ends_now = is_inserting() and not goes_on
  if not goes_on then
    -- Also when it hasn't begun yet.
    vim.cmd.stopinsert()
  end
  local latest = vim.uv.hrtime() + 1e9
  local has_gone_on = false
  local function go_on()
    if has_gone_on then
      return
    elseif not goes_on and is_inserting() then
      vim.defer_fn(go_on, 5)
      return
    elseif type_on and not is_inserting() and vim.uv.hrtime() < latest then
      -- The end of the terminal mode forgets that insert mode was wanted.
      type_on()
      vim.defer_fn(go_on, 5)
      return
    elseif goes_on then
      -- The windows that have closed can have taken `-- INSERT --` with them. Nothing less brings it
      -- back.
      vim.cmd('redraw!')
    elseif is_shifted and vim.api.nvim_win_is_valid(place.window) then
      -- One letter to the right of the last one that is there, the text has scrolled.
      vim.api.nvim_win_call(place.window, function()
        local now = vim.fn.winsaveview()
        if now.lnum == cursor[1] and now.col == cursor[2] and now.leftcol ~= place.left then
          vim.fn.winrestview({ leftcol = place.left })
        end
      end)
    end
    has_gone_on = true
    if done then
      done()
    end
  end
  if ends_now then
    table.insert(waiting, go_on)
    vim.api.nvim_feedkeys(util.OWN .. 'lua require("querent.typing").go_on()' .. vim.keycode('<CR>'), 'ni', false)
  end
  -- Also then: an error of something else can throw away the keys that are waiting.
  vim.schedule(go_on)
end

return M
