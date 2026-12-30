---
name: check-window
description: Look at and operate the window of the Groningen map editor on Linux, without opening anything on the desktop of the person. Use after every change in editor/src/ui.rs, editor/src/ui/ or what overlay.rs draws in the window, before saying that it works, and when asked for a screenshot of the editor.
---

# Checking the window

`window.py` starts a server and the editor with folders of their own on a headless mutter, runs your steps, and leaves pictures. A run takes about half a minute. It builds
first, so it always shows the code of now.

```sh
python3 .claude/skills/check-window/window.py <steps.py> <new folder>  # in the scratchpad; --size 900x560 for a small screen
```

It prints `ok` or `WRONG` for each check and ends with 1 when something was wrong. `sheet.png` in the folder has all pictures at once: read that one first.

## Steps

Write a file with `steps(t)`. `examples/feedback.py` is a whole one, and is also the test of feedback in the window.

```python
def steps(t):
    t.key('ctrl+tab')               # from the agents, where the window begins, to the map
    t.shot('map', settle=1)         # map.png
    t.click(1037, 918)              # also 'right'; t.move, t.drag((x, y), (x, y)), t.scroll(3)
    t.type('some text')
    t.key('w', hold=0.3)            # names: escape, enter, tab, backspace, left, shift, ...
    t.ok('it was kept', 'some text' in t.agent('feedback', do='list'))
    t.ok('the window rests', t.rest() < 3)
```

- `t.agent(tool, ...)` calls an MCP tool of this window. `look` with `user=True` says where the camera is, which shows whether keys or a drag moved it.
- `t.api(path, body, who)` is the API of the server as somebody else: `sam`, `kim` (who is at the window) or `owner`. `PEOPLE = {'kim': 'viewer'}` makes other people;
  `kim` must be one of them.
- `before(t)` fills the map before the window opens. Without it there are 300 x 300 m of ground and a house at (12, 20). The camera begins at (-60, -90, 55) and looks at (0, 0, 0).

## Working order

1. Run steps that only go there and take a picture. Read places to click from that picture, not from the code: text that wraps moves the buttons below it.
   Pictures have the pixels of the screen; in `sheet.png` they are half as large, each with 16 pixels of name above it.
2. Add the clicks, with an `ok` on what really happened: ask the server or the tools. A picture alone does not show that something was sent.
3. Look at the pictures as well. A check that passes says nothing about what is cut off or lies over something else.

## What to try

- Each way to do it: button, right click, keys. They take the focus in different ways. Type letters with w, a, s, d in them, and check that the camera stayed.
- Escape and Cancel, a click beside it, and flying again afterwards.
- `--size 900x560`, long texts, and nothing at all to show.
- `t.rest()`: the window must use no CPU while nothing changes. More than 3 % means that something draws all the time.

## Keep in mind

- Never open the window on the desktop of the person, and never on their data: their own editor is often running. The script keeps both apart, and also keeps the window from
  installing a release over their program. So do not start it by hand.
- Hyprland does not start headless on this computer, and mutter does not work with grim. Do not try these again.
- Do not build or test with cargo during a run: that replaces the program, and the window then says "Update available".
- When something does not start, the reason is in the logs in the folder: `window.log`, `before.log`, `server.log`, `mutter.log`.
- The map is small and made up. What only shows in the real city (speed, many labels) is for the person to look at: say that it was not checked.
- Several runs can go at the same time, each with a folder of its own. Delete the folders at the end: /tmp is memory.
- It needs mutter, pipewire, wireplumber, bubblewrap, GStreamer with the plugin of pipewire, and for Python gi and Pillow.
