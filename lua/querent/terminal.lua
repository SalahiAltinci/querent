--- Runs `querent` in a small terminal window. It asks its questions there, so a password never
--- passes through Neovim's own functions and logs.
local async = require('querent.async')
local float = require('querent.float')
local program = require('querent.program')
local util = require('querent.util')

local M = {}

--- Ends the recording of a macro. Its register gets back what it had before: Neovim tells that until
--- the recording ends, and with `qA` it is a macro to which somebody adds.
local function stop_recording(register)
  if register == '' then
    return
  end
  register = register:lower()
  local before, kind = vim.fn.getreg(register, 1, true), vim.fn.getregtype(register)
  vim.api.nvim_feedkeys('q', 'nx', false)
  vim.fn.setreg(register, before, kind)
end

--- The user doesn't expect that their recording is over. The `q` with which they want to end it
--- would begin another one.
local function swallow_last_q()
  if vim.fn.maparg('q', 'n') ~= '' then
    return
  end
  local function restore()
    pcall(vim.keymap.del, 'n', 'q')
  end
  vim.keymap.set('n', 'q', function()
    restore()
    util.say('the recording has ended already')
  end, { desc = 'Querent: Nothing' })
  vim.defer_fn(restore, 60000)
end

--- Runs a command and waits until the user has closed the window. Returns whether it worked. Has
--- to be called with `async.go`.
---
--- - `title`, and `footer` while it runs
--- - `width`, `height`
--- - `close`: close the window by itself when it worked
--- - `cwd`: the folder to run in
function M.run(command, options)
  if vim.fn.reg_executing() ~= '' then
    -- The rest of the macro would be typed into the questions.
    util.warn('a macro can\'t do this')
    return false
  end
  local recorded = vim.fn.reg_recording()
  if recorded ~= '' then
    -- Whatever is typed below would end up in this register, and from there in the shada file.
    stop_recording(recorded)
    swallow_last_q()
  end
  return async.wait(function(done)
    local before = vim.api.nvim_get_current_win()
    vim.cmd.stopinsert()
    local buffer = vim.api.nvim_create_buf(false, true)
    vim.bo[buffer].bufhidden = 'wipe'
    local place = float.place(options.width or 84, options.height or 18, {
      title = options.title,
      footer = (recorded ~= '' and ('Your recording into %s has ended. '):format(recorded) or '')
        .. (options.footer or 'Ctrl-C stops this'),
    })
    local window = vim.api.nvim_open_win(buffer, true, place)
    vim.wo[window].winhighlight = util.FLOAT:gsub('QuerentFloat,', 'Normal,', 1)
    local worked, job = false, nil
    local ended = false
    local function finish()
      if ended then
        return
      end
      ended = true
      pcall(vim.api.nvim_win_close, window, true)
      if vim.api.nvim_win_is_valid(before) then
        vim.api.nvim_set_current_win(before)
      end
      vim.schedule(function()
        done(worked)
      end)
    end
    job = vim.fn.jobstart(command, {
      term = true,
      cwd = options.cwd,
      on_exit = function(_, code)
        worked = code == 0
        if ended then
          return
        end
        if worked and options.close then
          finish()
          return
        end
        if vim.api.nvim_win_is_valid(window) then
          if vim.api.nvim_get_current_win() == window then
            vim.cmd.stopinsert()
          end
          vim.api.nvim_win_set_config(window, {
            footer = worked and ' Done. Enter closes this ' or ' This did not work. Enter closes this ',
            footer_pos = 'left',
          })
          -- Neovim closes the window by itself with the next key in terminal mode, without this.
          for _, key in ipairs({ '<CR>', 'q', '<Esc>' }) do
            vim.keymap.set({ 'n', 't' }, key, finish, { buffer = buffer, nowait = true })
          end
        end
      end,
    })
    vim.api.nvim_create_autocmd({ 'BufWipeout', 'BufDelete' }, {
      buffer = buffer,
      once = true,
      callback = function()
        vim.fn.jobstop(job)
        vim.schedule(finish)
      end,
    })
    -- The questions of the program use these keys. Many people map Esc in every terminal to leave
    -- its mode, which would keep it from the program. `Ctrl-\ Ctrl-N` does that here.
    if vim.api.nvim_buf_is_valid(buffer) then
      for _, key in ipairs({ '<Esc>', '<Up>', '<Down>', '<Left>', '<Right>' }) do
        vim.keymap.set('t', key, key, { buffer = buffer, nowait = true })
      end
    end
    -- None can begin while this is open. The key does nothing here outside of the terminal mode.
    vim.keymap.set('n', 'q', '<Nop>', { buffer = buffer, nowait = true })
    local watch = vim.api.nvim_create_autocmd('RecordingEnter', {
      callback = function()
        if vim.api.nvim_get_current_buf() == buffer then
          vim.schedule(function()
            stop_recording(vim.fn.reg_recording())
          end)
        end
      end,
    })
    vim.api.nvim_create_autocmd('WinClosed', {
      pattern = tostring(window),
      once = true,
      callback = function()
        vim.api.nvim_del_autocmd(watch)
      end,
    })
    vim.cmd.startinsert()
  end)
end

--- The same for a subcommand of `querent`.
function M.querent(arguments, options)
  local path, problem = program.find()
  if not path then
    util.warn(problem)
    return false
  end
  return M.run(vim.list_extend({ path }, arguments), options)
end

return M
