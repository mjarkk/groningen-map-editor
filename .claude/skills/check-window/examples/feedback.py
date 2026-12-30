"""Leaving, reading, resolving and deleting feedback in the window."""
import re


def before(t):
    t.agent('tiles', do='claim', at=[[-100, -100], [100, 100]])
    shape = lambda name, script, pos: t.agent('shape', why='trial', name=name, script=script, place=[{'pos': pos}])
    shape('ground', 'color(110,130,100)\nbox{at={0,0,0}, size={300,300,1}}', [0, 0, 0])
    shape('house', 'color(180,80,60)\nbox{at={0,0,0}, size={8,8,6}}', [12, 20, 1])
    leave = lambda who, at, text: t.api('/feedback', {'at': at, 'text': text}, who)
    leave('sam', [12, 20, 7], 'The roof is flat')
    leave('kim', [-20, -10, 1], 'A bench is missing here')
    leave('sam', [140, 140, 1], 'Too far to show')


def steps(t):
    all = lambda: {f['id']: f for f in t.api('/feedback')['feedback']}
    view = lambda: re.search(r'looks from (.*?), fov', t.agent('look', user=True, width=64)).group(1)
    t.key('ctrl+tab')
    t.shot('map', settle=1)

    t.click(1000, 373)
    t.shot('reading')
    t.click(1062, 128)
    t.shot('resolved')
    t.ok('Resolve in the card', all()[1].get('resolved', {}).get('by') == 'kim')
    t.click(950, 526)
    t.click(938, 128)
    t.shot('deleted')
    t.ok('Delete of what is mine', 2 not in all())

    t.click(1037, 918)
    t.shot('placing')
    start = view()
    t.drag((700, 650), (760, 650))
    turned = view()
    t.ok('a drag while placing only turns the camera', turned != start)
    t.click(600, 700)
    t.type('was dead')
    t.key('shift+enter')
    t.type('second line')
    t.shot('writing')
    t.ok('typing does not fly', view() == turned)
    t.ok('nothing is sent before Enter', len(all()) == 2)
    t.key('enter')
    t.shot('sent')
    t.ok('Enter sends it', [f['text'] for f in all().values() if f['by'] == 'kim'] == ['was dead\nsecond line'])

    t.click(1200, 700, 'right')
    t.type('was right')
    t.shot('right')
    t.ok('typing does not fly after a right click', view() == turned)
    t.key('enter')
    t.shot('sent_right')
    t.ok('a right click leaves it too', 'was right' in [f['text'] for f in all().values()])
    t.click(1200, 600, 'right')
    t.type('no')
    t.key('escape')
    t.key('enter')
    t.ok('Escape cancels', len(all()) == 4)
    t.key('w', hold=0.3)
    t.ok('the keys fly again', view() != turned)
    rest = t.rest()
    t.ok(f'the window rests: {rest:.1f} % of a core', rest < 3)
