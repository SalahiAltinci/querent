--- Runs `querent` in a small terminal window. It asks its questions there, so a password never
--- passes through Neovim's own functions and logs.
local async = require('querent.async')
local float = require('querent.float')
local program = require('querent.program')
local typing = require('querent.typing')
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
  vim.cmd.normal({ 'q', bang = true })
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

--- Begins the terminal mode, once an insert mode from before has ended. Until then the window is
--- there already, so that no key goes to the text behind it.
local function begin_typing(window, runs)
  async.go(function()
    typing.leave()
    if runs() and vim.api.nvim_get_current_win() == window then
      vim.cmd.startinsert()
    end
  end)
end

--- What somebody may type into a question, in most languages with Latin letters.
local LETTERS = {}
for _, range in ipairs({ { 0x20, 0x7e }, { 0xa1, 0x24f } }) do
  for code = range[1], range[2] do
    table.insert(LETTERS, ({ [' '] = '<Space>', ['<'] = '<lt>', ['|'] = '<Bar>' })[vim.fn.nr2char(code)] or vim.fn.nr2char(code))
  end
end

--- Lets everything that is typed reach the program, as long as it `runs`. What it asks for can be a
--- passphrase, and outside of the terminal mode its letters would be commands: those behind a `:`
--- would be kept in the history of commands, and that in a file.
local function keep_typing(buffer, window, runs)
  -- A click into the window would end the terminal mode.
  for _, key in ipairs({ '<LeftMouse>', '<LeftDrag>', '<2-LeftMouse>', '<3-LeftMouse>', '<4-LeftMouse>' }) do
    vim.keymap.set('t', key, function()
      return runs() and vim.fn.getmousepos().winid == window and '' or key
    end, { buffer = buffer, expr = true })
  end
  -- The wheel ends it too, and so does `Ctrl-\ Ctrl-N`. The next letter begins it again.
  local function back_with(key, letter)
    for mode, before in pairs({ n = 'i', x = '<Esc>i' }) do
      vim.keymap.set(mode, key, function()
        return runs() and before .. letter or key
      end, { buffer = buffer, expr = true, nowait = true })
    end
  end
  for _, letter in ipairs(LETTERS) do
    -- With these, people go back to it in every other terminal.
    back_with(letter, letter:find('^[iIaA]$') and '' or letter)
  end
  for _, key in ipairs({ '<CR>', '<BS>', '<Tab>', '<C-c>', '<Up>', '<Down>', '<Left>', '<Right>' }) do
    back_with(key, key)
  end
  back_with('<Esc>', '')
  vim.api.nvim_create_autocmd('WinEnter', {
    buffer = buffer,
    callback = function()
      begin_typing(window, runs)
    end,
  })
end

--- Runs a command and waits until the user has closed the window. Returns whether it worked. Has
--- to be called with `async.go`.
---
--- - `title`, and `footer` while it runs
--- - `asks`: it asks questions, so all that is typed is for the program
--- - `width`, `height`
--- - `close`: close the window by itself when it worked
--- - `cwd`: the folder to run in
function M.run(command, options)
  if vim.v.exiting ~= vim.NIL then
    return false
  elseif vim.fn.reg_executing() ~= '' then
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
    local before = typing.remember()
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
    local ended, is_over = false, false
    local function finish()
      if ended then
        return
      end
      ended = true
      pcall(vim.api.nvim_win_close, window, true)
      typing.back(before, function()
        done(worked)
      end)
    end
    job = vim.fn.jobstart(command, {
      term = true,
      cwd = options.cwd,
      on_exit = function(_, code)
        worked, is_over = code == 0, true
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
    local function runs()
      return not is_over and not ended
    end
    if options.asks then
      keep_typing(buffer, window, runs)
    end
    local watch = vim.api.nvim_create_autocmd('RecordingEnter', {
      callback = function()
        if vim.api.nvim_get_current_buf() == buffer then
          vim.schedule(function()
            stop_recording(vim.fn.reg_recording())
          end)
        end
      end,
    })
    -- Before it leaves, Neovim waits for its programs. One that has only just started may never
    -- hear that its terminal is gone.
    local leaving = vim.api.nvim_create_autocmd('VimLeavePre', {
      callback = function()
        local found, process = pcall(vim.fn.jobpid, job)
        if found then
          vim.uv.kill(process, 'sigterm')
        end
      end,
    })
    vim.api.nvim_create_autocmd('WinClosed', {
      pattern = tostring(window),
      once = true,
      callback = function()
        vim.api.nvim_del_autocmd(watch)
        vim.api.nvim_del_autocmd(leaving)
      end,
    })
    begin_typing(window, runs)
  end)
end

--- The same for a subcommand of `querent`.
function M.querent(arguments, options)
  local path, problem = program.find()
  if not path then
    util.warn(problem)
    return false
  end
  return M.run(vim.list_extend({ path }, arguments), vim.tbl_extend('keep', { asks = true }, options))
end

return M
