#!/usr/bin/env python3
"""Opens the editor on a screen that nobody sees, with a server of its own, and runs a file with steps in it. See SKILL.md."""
import argparse, base64, json, os, pathlib, shutil, signal, socket, subprocess, sys, time, traceback, urllib.error, urllib.request

REPO = pathlib.Path(__file__).resolve().parents[3]
BUILT = REPO / 'target/debug'
OWNER = 'the-owner-of-a-trial-that-nobody-else-reaches'
NEEDS = ['bwrap', 'dbus-run-session', 'mutter', 'pipewire', 'wireplumber', 'gst-launch-1.0']
KEYS = {'escape': 0xFF1B, 'enter': 0xFF0D, 'tab': 0xFF09, 'backspace': 0xFF08, 'delete': 0xFFFF, 'space': 0x20,
        'left': 0xFF51, 'up': 0xFF52, 'right': 0xFF53, 'down': 0xFF54, 'shift': 0xFFE1, 'ctrl': 0xFFE3, 'alt': 0xFFE9}
BUTTONS = {'left': 272, 'right': 273, 'middle': 274}


def wait(ask, what, most=20):
    end, last = time.time() + most, None
    while time.time() < end:
        try:
            if got := ask():
                return got
        except Exception as e:
            last = e
        time.sleep(0.1)
    raise TimeoutError(f'waited {most} s for {what}: {last}')


def http(url, body=None, headers=None):
    data = None if body is None else json.dumps(body).encode()
    ask = urllib.request.Request(url, data, {'content-type': 'application/json', **(headers or {})})
    with urllib.request.urlopen(ask, timeout=30) as answer:
        return answer.headers, answer.read().decode()


def free_port():
    with socket.socket() as s:
        s.bind(('127.0.0.1', 0))
        return s.getsockname()[1]


class Agent:
    """The MCP tools of a running editor."""

    def __init__(self, port):
        self.url, self.count = f'http://127.0.0.1:{port}/mcp', 0
        self.headers = {'accept': 'application/json, text/event-stream'}
        hello = {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': 'trial', 'version': '1'}}
        headers, _ = self.ask('initialize', hello)
        self.headers |= {'mcp-session-id': headers['mcp-session-id'], 'mcp-protocol-version': '2025-06-18'}
        http(self.url, {'jsonrpc': '2.0', 'method': 'notifications/initialized'}, self.headers)

    def ask(self, method, params):
        self.count += 1
        headers, text = http(self.url, {'jsonrpc': '2.0', 'id': self.count, 'method': method, 'params': params}, self.headers)
        for line in text.splitlines():
            line = line.removeprefix('data:').strip()
            if line.startswith('{') and (answer := json.loads(line)).get('id') == self.count:
                return headers, answer
        raise RuntimeError(text)

    def __call__(self, tool, *, may_fail=False, picture=None, **args):
        result = self.ask('tools/call', {'name': tool, 'arguments': {'agent': 'trial', **args}})[1]['result']
        text = '\n'.join(c['text'] for c in result['content'] if c['type'] == 'text')
        if result.get('isError') and not may_fail:
            raise RuntimeError(f'{tool}: {text}')
        if picture:
            data = next(c['data'] for c in result['content'] if c['type'] == 'image')
            pathlib.Path(picture).write_bytes(base64.b64decode(data))
        return text


class Trial:
    def __init__(self, out, size):
        self.out, self.size, self.running, self.wrong = out, size, [], 0
        self.agent = self.window = None

    def start(self, name, args, **env):
        log = open(self.out / f'{name}.log', 'w')
        p = subprocess.Popen(args, env={**os.environ, **env}, stdout=log, stderr=subprocess.STDOUT)
        self.running.append(p)
        return p

    def stop(self, p):
        p.terminate()
        try:
            p.wait(10)
        except subprocess.TimeoutExpired:
            p.kill()

    def serve(self, people):
        self.url = f'http://127.0.0.1:{(port := free_port())}'
        self.start('server', [BUILT / 'groningen-map-server'], DATA_DIR=str(self.out / 'server'), OWNER_TOKEN=OWNER, LISTEN=f'127.0.0.1:{port}')
        wait(lambda: http(self.url + '/health'), 'the server')
        self.tokens = {'owner': OWNER}
        for name, role in people.items():
            self.tokens[name] = self.api('/people', {'name': name, 'role': role})['token']

    def api(self, path, body=None, who='owner'):
        """The API of docs/server.md, as somebody else would use it."""
        return json.loads(http(f'{self.url}/api/v1{path}', body, {'authorization': f'Bearer {self.tokens[who]}'})[1])

    def edit(self, name, args, **env):
        port = free_port()
        # The address of the releases is a dead one: the window would install a newer release over the program of the person.
        env |= {'XDG_DATA_HOME': str(self.out / 'home'), 'XDG_CONFIG_HOME': str(self.out / 'home/config'), 'GME_SERVER': self.url,
                'GME_RELEASES': 'http://127.0.0.1:1', 'AGENTIC_PORT': str(port), 'AGENTIC_VIDEO_MB': '1024'}
        p = self.start(name, [BUILT / 'groningen-map-editor', *args, *([str(port)] if args else [])], **env)
        self.agent = wait(lambda: Agent(port), f'{name} (see {name}.log)', 30)
        return p

    def screen(self):
        from gi.repository import Gio, GLib
        self.variant = GLib.Variant
        self.start('pipewire', ['pipewire'])
        self.start('wireplumber', ['wireplumber'])
        self.start('mutter', ['mutter', '--headless', '--wayland', '--no-x11', '--wayland-display', 'trial-0', '--virtual-monitor', self.size])
        self.bus = Gio.bus_get_sync(Gio.BusType.SESSION)
        remote, cast = 'org.gnome.Mutter.RemoteDesktop', 'org.gnome.Mutter.ScreenCast'
        self.session = wait(lambda: self.dbus(remote, '/org/gnome/Mutter/RemoteDesktop', remote, 'CreateSession')[0], 'mutter')
        of = self.dbus(remote, self.session, 'org.freedesktop.DBus.Properties', 'Get', '(ss)', remote + '.Session', 'SessionId')[0]
        casting = self.dbus(cast, '/org/gnome/Mutter/ScreenCast', cast, 'CreateSession', '(a{sv})', {'remote-desktop-session-id': GLib.Variant('s', of)})[0]
        self.stream = self.dbus(cast, casting, cast + '.Session', 'RecordMonitor', '(sa{sv})', '', {'cursor-mode': GLib.Variant('u', 1)})[0]
        nodes = []
        self.bus.signal_subscribe(cast, cast + '.Stream', 'PipeWireStreamAdded', self.stream, None, 0, lambda *a: nodes.append(a[5].unpack()[0]))
        self.dbus(remote, self.session, remote + '.Session', 'Start')
        def told():
            GLib.MainContext.default().iteration(False)
            return nodes
        wait(told, 'the pictures of mutter')
        # `leaky` keeps the pictures of now when they come faster than they are written.
        self.start('pictures', ['gst-launch-1.0', '-q', 'pipewiresrc', f'path={nodes[0]}', 'always-copy=true', 'keepalive-time=200', '!',
                                'queue', 'leaky=downstream', 'max-size-buffers=1', '!', 'videoconvert', '!', 'pngenc', 'compression-level=1', '!',
                                'multifilesink', 'max-files=4', f'location={self.out}/frame%06d.png'])

    def dbus(self, to, path, face, call, kinds=None, *args):
        args = self.variant(kinds, args) if kinds else None
        return self.bus.call_sync(to, path, face, call, args, None, 0, 5000, None).unpack()

    def input(self, call, kinds, *args, pause=0.02):
        face = 'org.gnome.Mutter.RemoteDesktop'
        self.dbus(face, self.session, face + '.Session', call, kinds, *args)
        time.sleep(pause)

    # What steps use. Places are pixels of a picture that `shot` made.

    def move(self, x, y):
        self.input('NotifyPointerMotionAbsolute', '(sdd)', self.stream, float(x), float(y), pause=0.15)

    def button(self, down, which='left'):
        self.input('NotifyPointerButton', '(ib)', BUTTONS[which], down, pause=0.08)

    def click(self, x, y, which='left'):
        self.move(x, y)
        self.button(True, which)
        self.button(False, which)
        time.sleep(0.4)

    def drag(self, start, to):
        self.move(*start)
        self.button(True)
        for i in range(1, 6):
            self.move(*(a + (b - a) * i / 5 for a, b in zip(start, to)))
        self.button(False)
        time.sleep(0.3)

    def scroll(self, notches):
        """Up is more than 0."""
        for _ in range(abs(notches)):
            self.input('NotifyPointerAxisDiscrete', '(ui)', 0, -1 if notches > 0 else 1, pause=0.05)
        time.sleep(0.3)

    def key(self, keys, hold=0.0):
        """`escape`, `w`, `ctrl+tab`."""
        codes = [KEYS.get(k) or ord(k) for k in keys.split('+')]
        for c in codes:
            self.input('NotifyKeyboardKeysym', '(ub)', c, True)
        time.sleep(hold)
        for c in reversed(codes):
            self.input('NotifyKeyboardKeysym', '(ub)', c, False)
        time.sleep(0.25)

    def type(self, text):
        for c in text:
            self.input('NotifyKeyboardKeysym', '(ub)', ord(c), True)
            self.input('NotifyKeyboardKeysym', '(ub)', ord(c), False)
        time.sleep(0.3)

    def shot(self, name, settle=0.5):
        """What the window shows now, as <name>.png."""
        frames = lambda: sorted(self.out.glob('frame*.png'))
        time.sleep(settle)
        before = frames()[-1:]
        # The last one may still be being written.
        new = wait(lambda: len(f := [p for p in frames() if [p] > before]) > 1 and f, 'a new picture')
        shutil.copy(new[-2], self.out / f'{name}.png')

    def ok(self, what, yes):
        self.wrong += not yes
        print('ok    ' if yes else 'WRONG ', what)

    def rest(self, seconds=6):
        """Percents of one core that the window uses while nothing happens."""
        def used():
            fields = pathlib.Path(f'/proc/{self.window.pid}/stat').read_text().rsplit(')', 1)[1].split()
            return (int(fields[11]) + int(fields[12])) / os.sysconf('SC_CLK_TCK')
        time.sleep(3)
        before = used()
        time.sleep(seconds)
        return (used() - before) / seconds * 100


def some_ground(t):
    """What is in the map when the steps do not say it: ground of 300 x 300 m with a house."""
    t.agent('tiles', do='claim', at=[[-100, -100], [100, 100]])
    shape = lambda name, script, pos: t.agent('shape', why='trial', name=name, script=script, place=[{'pos': pos}])
    shape('ground', 'color(110,130,100)\nbox{at={0,0,0}, size={300,300,1}}', [0, 0, 0])
    shape('house', 'color(180,80,60)\nbox{at={0,0,0}, size={8,8,6}}', [12, 20, 1])


def inside(steps, out, size):
    t = Trial(out, size)
    try:
        exec(compile(steps.read_text(), steps, 'exec'), space := {})
        t.serve(space.get('PEOPLE', {'kim': 'member', 'sam': 'member'}))
        first = t.edit('before', ['serve', 'map'], GME_TOKEN=t.tokens['kim'])
        space.get('before', some_ground)(t)
        t.agent('project', do='save')
        t.stop(first)
        t.screen()
        t.window = t.edit('window', [], WAYLAND_DISPLAY='trial-0')
        time.sleep(1)
        # The first click after the pointer appears is lost.
        w, h = map(int, size.split('x'))
        t.move(w / 2, h / 2)
        t.move(w / 2 + 5, h / 2)
        space['steps'](t)
    except Exception:
        t.wrong += 1
        traceback.print_exc(file=sys.stdout)
        if any(out.glob('frame*.png')):
            t.shot('failed')
    finally:
        for p in reversed(t.running):
            t.stop(p)
        for frame in out.glob('frame*.png'):
            frame.unlink()
    return t.wrong


def sheet(out, names):
    """All pictures in one, two beside each other, to look at once."""
    from PIL import Image, ImageDraw
    pictures = [Image.open(out / f'{n}.png').convert('RGB') for n in names]
    if not pictures:
        return
    w, h = pictures[0].width // 2, pictures[0].height // 2
    whole = Image.new('RGB', (w * min(2, len(pictures)), (h + 16) * ((len(pictures) + 1) // 2)))
    for i, (name, p) in enumerate(zip(names, pictures)):
        x, y = w * (i % 2), (h + 16) * (i // 2)
        whole.paste(p.resize((w, h)), (x, y + 16))
        ImageDraw.Draw(whole).text((x + 4, y + 2), name, 'yellow')
    whole.save(out / 'sheet.png')


def main():
    ask = argparse.ArgumentParser(description=__doc__)
    ask.add_argument('steps', type=pathlib.Path)
    ask.add_argument('out', type=pathlib.Path, help='a new folder, for the pictures and logs')
    ask.add_argument('--size', default='1600x950', help='of the screen; the window fills it')
    ask.add_argument('--inside', action='store_true', help=argparse.SUPPRESS)
    a = ask.parse_args()
    steps, out = a.steps.resolve(), a.out.resolve()
    if a.inside:
        sys.exit(min(inside(steps, out, a.size), 1))

    if missing := [n for n in NEEDS if not shutil.which(n)]:
        sys.exit(f'not installed: {", ".join(missing)}')
    if out.exists() and any(out.iterdir()):
        sys.exit(f'{out} is not empty')
    subprocess.run(['cargo', 'build', '-q', '-p', 'server', '-p', 'editor'], cwd=REPO, check=True)
    run = out / 'run'
    run.mkdir(parents=True)
    run.chmod(0o700)
    # A session bus, runtime folder and processes of its own: nothing reaches the desktop of the person, and all of it ends together.
    # /mnt because sockets have to have short names.
    private = ['bwrap', '--dev-bind', '/', '/', '--bind', run, '/mnt', '--unshare-pid', '--proc', '/proc', '--die-with-parent',
               '--unsetenv', 'WAYLAND_DISPLAY', '--unsetenv', 'DISPLAY', '--setenv', 'XDG_RUNTIME_DIR', '/mnt', '--setenv', 'XDG_CACHE_HOME', out / 'cache']
    again = ['dbus-run-session', '--', sys.executable, __file__, steps, out, '--size', a.size, '--inside']
    with open(out / 'desktop.log', 'w') as log:
        p = subprocess.Popen([*private, *again], stderr=log)
        try:
            code = p.wait(180)
        except (subprocess.TimeoutExpired, KeyboardInterrupt):
            p.send_signal(signal.SIGKILL)
            code = 'it took longer than three minutes'
    made = sorted((f for f in out.glob('*.png')), key=lambda f: f.stat().st_mtime)
    sheet(out, [f.stem for f in made])
    print('pictures:', ', '.join(f.name for f in made), '| all in one:', out / 'sheet.png')
    sys.exit(code)


main()
