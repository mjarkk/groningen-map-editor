-- Loads the map around the camera. Written by map-transformers/beamng of the Groningen map editor; do not change it here.
--
-- What is where, from near to far:
--   near     every triangle of the original with its trees, per square of 256 m, as far as the budget reaches
--   middle   the same square as one simple shape with a picture on it, and its trees as boards, shown where near is not loaded
--   coarse   4 x 4 of those as one, always there, shown where the middle ones are not loaded
--   classes  other repeated models such as lamps, and water, each kind from as far as it can be seen
--   pins     one copy of every repeated model that is used within some kilometres, deep under the map, so that more copies
--            cost next to nothing
--
-- What cars hit is never rebuilt while driving, which would freeze the game. It is in models of its own (solids) that are in
-- the level file. The game builds its collision from them when the level starts and keeps it when they are deleted, which
-- frees their memory. Only then is the rest loaded. When something else rebuilds the collision later, as missions do, they
-- are loaded once more.
--
-- settings/groningen_stream.json in the user folder of the game can hold {"detail": 0.6} to load less on a slower computer.

local M = {}

local TAG = "map_stream"
local MOVE = 15        -- metres that the camera goes before the next plan
local JUMP = 300       -- metres in one go after which everything is loaded at once
local CALM = 2.5       -- milliseconds for loading in one frame
local REST = 0.15      -- seconds between such frames: any change makes the game write its list of all objects anew
local CLOSE = 130      -- metres within which there is no rest, and up to
local FAR = 400        -- here ever more
local MOST = 520       -- metres from which the near squares are never needed: a pixel of the middle view is no larger than one on the screen
local REFINE = 700     -- metres within which a coarse square makes way for the middle ones
local READY = 330      -- metres from which the middle view of a loaded near square is kept at hand
local WAIT = 5         -- seconds until the game has freed the memory of what was deleted
local PATIENCE = 2     -- seconds for the game to build collision before it is asked to
local GIVE_UP = 20
local SLOW = 25        -- milliseconds that are worth a line in the log
local REPORTS = 60
local EVERY = 10       -- seconds between two lines in the log about the speed of the game, at most
local LINES = 90

local data, group, budget
local near, middle, coarse, props, pins    -- lists of units
local todo, head = {}, 1             -- units to work on, in order
local planned                        -- where the last plan was made
local rest = 0                       -- seconds still to wait
local solids = {}                    -- ids of the collision models while they are loaded
local lit = {}                       -- id -> colour of what shines at night
local night = false
local looked = 0                     -- seconds since the last look at the time of day
local relight                        -- ids that still have to change
local stage, waited, asked           -- "unload", "collision", "freeing", then "run"; seconds in it
local paused, screen
local reports = 0
local clocked = {created = 0, deleted = 0, ms = 0}
local speed, lines, last             -- what was measured since the last line about it, how many there were, and where

local function report(...)
  if reports >= REPORTS then return end
  reports = reports + 1
  log("I", TAG, string.format(...))
end

local function make(text)
  local id = Sim.deserializeObjectFromText(text, true, true)
  local object = id and scenetree.findObjectById(id)
  if not object then return false end
  object.canSave = false
  return id
end

local function delete(id)
  lit[id] = nil
  local object = id and scenetree.findObjectById(id)
  if object then object:delete() end
end

local function hide(u, hidden)
  if u.hidden == hidden then return end
  u.hidden = hidden
  for _, id in ipairs(u.ids) do
    local object = id and scenetree.findObjectById(id)
    if object then object:setHidden(hidden) end
  end
end

-- the game switches only what was there when the level started
local function glow(text)
  local colour = string.match(text, '"nightEmissiveColor":"([^"]*)"')
  if not colour then return nil end
  local r, g, b = string.match(colour, "([%d.]+) ([%d.]+) ([%d.]+)")
  if not r then return nil end
  return string.format("%f %f %f 1", r / 255, g / 255, b / 255)
end

local function light(id)
  local object = scenetree.findObjectById(id)
  if not object then return end
  object:setField("instanceColor", 0, night and lit[id] or "0 0 0 1")
  if object.updateInstanceRenderData then object:updateInstanceRenderData() end
end

local function isNight()
  local state = core_environment and core_environment.getLightState and core_environment.getLightState()
  return state ~= nil and state.isNight == true
end

-- one object of a unit
local function create(u)
  local n = #u.ids + 1
  local text
  if u.objects then
    -- the text is read in place and written into: every object needs a new one
    text = u.objects[n] .. " "
  else
    if not u.lines then
      u.lines, u.from = readFile(data.root .. u.file) or "", 1
      -- half of one that was being removed is completed again
      for _ = 1, n - 1 do u.from = (string.find(u.lines, "\n", u.from, true) or #u.lines) + 1 end
    end
    local to = string.find(u.lines, "\n", u.from, true)
    if not to then
      u.count = n - 1
      log("E", TAG, u.file .. " has fewer objects than expected")
      return
    end
    text = string.sub(u.lines, u.from, to - 1)
    u.from = to + 1
  end
  local colour = glow(text)
  local shape = string.match(text, '"shapeName":"([^"]*)"')
  local clock = hptimer()
  local id = make(text)
  u.ids[n] = id
  if n == 1 then
    u.hidden = false
  elseif u.hidden and id then
    scenetree.findObjectById(id):setHidden(true)
  end
  if id and colour then
    lit[id] = colour
    if night then light(id) end
  end
  local ms = clock:stop()
  if ms > SLOW then report("slow: %.0f ms to create %s", ms, tostring(shape)) end
  clocked.created = clocked.created + 1
  if #u.ids >= u.count then u.lines = nil end
end

local function complete(u)
  return u ~= nil and not u.leaving and #u.ids > 0 and #u.ids >= u.count
end

-- what stands in for what: near for middle, and all middle ones of a group for the coarse one
local function settle(c)
  local ready = c.refine
  for _, m in ipairs(c.middle) do
    if not complete(m) and not complete(m.near) then ready = false end
  end
  if #c.ids == 0 then ready = true end
  for _, m in ipairs(c.middle) do
    hide(m, not ready or complete(m.near))
  end
  hide(c, ready)
end

local function remove(u)
  if not u.leaving then
    -- first the view that takes its place
    u.leaving = true
    if u.behind then settle(u.behind) end
  end
  delete(table.remove(u.ids))
  u.lines = nil
  clocked.deleted = clocked.deleted + 1
end

-- one step for a unit; true when it is as it should be
local function step(u)
  if u.want then
    u.leaving = false
    if #u.ids < u.count then create(u) end
    if #u.ids < u.count then return false end
  else
    if #u.ids > 0 then remove(u) end
    if #u.ids > 0 then return false end
  end
  if u.behind then settle(u.behind) end
  return true
end

local function off(b, x, y)
  local dx = math.max(b[1] - x, 0, x - b[3])
  local dy = math.max(b[2] - y, 0, y - b[4])
  return math.sqrt(dx * dx + dy * dy)
end

local function byOff(a, b)
  if a.rank ~= b.rank then return a.rank < b.rank end
  return a.index < b.index
end

local function plan(x, y)
  planned = {x = x, y = y}
  -- what is loaded counts as a little nearer, so that nothing comes and goes at an edge
  for _, u in ipairs(near) do
    u.off = off(u.box, x, y)
    u.rank = u.want and u.off * 0.9 - 10 or u.off
  end
  table.sort(near, byOff)
  local slots, triangles, full = data.fixed.slots, data.fixed.triangles, false
  for _, u in ipairs(pins) do
    u.off = math.huge
    for _, b in ipairs(u.boxes) do u.off = math.min(u.off, off(b, x, y)) end
    u.want = u.off < data.keep * (#u.ids > 0 and 1.08 or 1)
    if u.want then slots, triangles = slots + u.slots, triangles + u.triangles end
  end
  for _, u in ipairs(near) do
    slots, triangles = slots + u.slots, triangles + u.triangles
    full = full or slots > budget.slots or triangles > budget.triangles or u.rank > MOST
    u.want = not full
  end
  for _, c in ipairs(coarse) do
    c.off = off(c.box, x, y)
    c.want = true -- also where nobody sees it while driving: the map of the game looks at the whole city
    c.refine = c.off < REFINE * (c.refine and 1.1 or 1)
    for _, m in ipairs(c.middle) do
      if m.near and (m.near.want or (#m.near.ids > 0 and m.near.off < 2 * MOST)) then c.refine = true end
    end
    for _, m in ipairs(c.middle) do
      m.off = off(m.box, x, y)
      -- under a loaded near square it is not seen; it comes back before that one goes
      m.want = c.refine and (not complete(m.near) or not m.near.want or m.off > READY)
    end
  end
  for _, u in ipairs(props) do
    u.off = off(u.box, x, y)
    u.want = u.off < u.reach * (u.always and 1 or budget.reach) * (#u.ids > 0 and 1.08 or 1)
  end

  local list = {}
  local function add(u, order)
    if u.want and #u.ids < u.count then
      u.order = order
    elseif not u.want and #u.ids > 0 then
      u.order = order
    else
      return
    end
    list[#list + 1] = u
  end
  for _, c in ipairs(coarse) do add(c, -1e6 + c.off) end
  for _, u in ipairs(pins) do add(u, u.want and u.off * 400 / data.keep or -1e5) end
  -- all of them before any near square: a coarse view goes only when its whole group is there, and would show through until then
  for _, u in ipairs(middle) do add(u, u.want and u.off * 0.1 - 1000 or 1e5) end
  for _, u in ipairs(near) do
    -- removals make room for the rest, but a square only goes when its view is there
    local m = u.view
    local gone = m and m.want and not complete(m) and m.off * 0.1 - 999 or -1e5
    add(u, u.want and u.off or gone)
  end
  -- Copies that are no longer wanted go first. In the city there is always something to load, so they would never get their turn.
  for _, u in ipairs(props) do add(u, u.want and u.off * 400 / u.reach or -1e5) end
  table.sort(list, function(a, b)
    if a.order ~= b.order then return a.order < b.order end
    return a.index < b.index
  end)
  todo, head = list, 1
  for _, c in ipairs(coarse) do settle(c) end
end

local function work(limit)
  local clock = hptimer()
  while todo[head] do
    if step(todo[head]) then head = head + 1 end
    if limit and clock:stop() > limit then break end
  end
  clocked.ms = clock:stop()
  return clocked.ms
end

local function relightSome(limit, dt)
  looked = looked + dt
  local now = night
  if looked > 0.5 then now, looked = isNight(), 0 end
  if now ~= night then
    night, relight = now, {}
    for id in pairs(lit) do relight[#relight + 1] = id end
  end
  local clock = relight and hptimer()
  while relight do
    local id = table.remove(relight)
    if not id then relight = nil break end
    if lit[id] then light(id) end
    if limit and clock:stop() > limit then break end
  end
end

local function loadSolids()
  solids = {}
  for _, o in ipairs(data.solids) do
    local fields = {}
    for k, v in pairs(o) do fields[k] = v end
    fields.persistentId = nil
    fields.__parent = data.home
    local id = make(jsonEncode(fields))
    if id then solids[#solids + 1] = id end
  end
end

-- whether cars hit the solids: a ray from just above a point of one ends on it
local function built()
  for _, p in ipairs(data.probes) do
    local at = castRayStatic(vec3(p[1], p[2], p[3] + 0.5), vec3(0, 0, -1), 1)
    if math.abs(at - 0.5) < 0.1 then return true end
  end
  return false
end

local function enter(name)
  stage, waited, asked = name, 0, false
end

local function release()
  if paused then
    paused = false
    simTimeAuthority.pause(false)
  end
  if screen then
    screen = false
    core_gamestate.requestExitLoadingScreen(TAG)
  end
end

local function eye()
  return core_camera.getPosition()
end

local function everything()
  local all = {}
  for _, list in ipairs({near, middle, coarse, props, pins}) do
    for _, u in ipairs(list) do all[#all + 1] = u end
  end
  return all
end

-- all that is needed here at once
local function fill(at)
  local clock = hptimer()
  night = isNight()
  plan(at.x, at.y)
  work(nil)
  rest = 0
  local loaded, failed, reach = 0, 0, 0
  for _, u in ipairs(everything()) do
    for _, id in ipairs(u.ids) do
      if id then loaded = loaded + 1 else failed = failed + 1 end
    end
  end
  for _, u in ipairs(near) do
    if u.want then reach = math.max(reach, u.off) end
  end
  log("I", TAG, string.format("%d objects around (%.0f, %.0f) after %.0f ms; full detail up to %.0f m", loaded, at.x, at.y,
    clock:stop(), reach))
  if failed > 0 then log("E", TAG, failed .. " objects could not be created") end
end

local function lost()
  log("I", TAG, "the collision was rebuilt without the map: loading it again")
  if ui_message then ui_message("Restoring the collision of the map…", 15) end
  if not simTimeAuthority.getPause() then
    paused = true
    simTimeAuthority.pause(true)
  end
  for _, u in ipairs(everything()) do
    if not u.keep then
      while #u.ids > 0 do delete(table.remove(u.ids)) end
      u.want, u.lines, u.hidden, u.leaving = false, nil, false, false
    end
  end
  todo, head, planned = {}, 1, nil
  enter("unload")
end

local function start(home)
  local clock = hptimer()
  data = jsonReadFile(home .. "art/map/stream.json")
  if not data then
    log("E", TAG, "stream.json cannot be read: most of the map is missing")
    return
  end
  data.root = "/" .. home
  local settings = jsonReadFile("settings/groningen_stream.json")
  local detail = math.max(0.3, math.min(1.25, tonumber(settings and settings.detail) or 1))
  budget = {slots = data.budget.slots * detail, triangles = data.budget.triangles * detail, reach = math.min(1, detail)}

  near, middle, coarse, props, pins = data.near, data.middle, data.coarse, {}, data.pins
  local index = 0
  local function unit(u, side)
    index = index + 1
    u.index, u.ids, u.want, u.hidden, u.off = index, {}, false, false, 0
    u.count = u.count or #u.objects
    if side then u.box = {u.x * side, u.y * side, (u.x + 1) * side, (u.y + 1) * side} end
  end
  local groups, squares = {}, {}
  for _, c in ipairs(coarse) do
    unit(c, data.side * data.group)
    c.middle, groups[c.x .. " " .. c.y] = {}, c
  end
  for _, m in ipairs(middle) do
    unit(m, data.side)
    squares[m.x .. " " .. m.y] = m
    local c = groups[math.floor(m.x / data.group) .. " " .. math.floor(m.y / data.group)]
    if c then
      m.behind = c
      table.insert(c.middle, m)
    end
  end
  for _, u in ipairs(near) do
    unit(u)
    local m = squares[u.x .. " " .. u.y]
    if m then m.near, u.view, u.behind = u, m, m.behind end
  end
  for _, class in ipairs(data.classes) do
    for _, u in ipairs(class.units) do
      unit(u)
      u.reach, u.always = class.reach, class.always
      props[#props + 1] = u
    end
  end
  for _, u in ipairs(pins) do
    unit(u)
    u.keep = true
  end

  group = createObject("SimGroup")
  group:registerObject(data.home)
  group.canSave = false
  if scenetree.MissionGroup then scenetree.MissionGroup:addObject(group) end
  solids = {}
  for _, o in ipairs(data.solids) do
    local object = scenetree.findObject(o.name)
    if object then solids[#solids + 1] = object:getID() end
  end
  screen = true
  core_gamestate.requestEnterLoadingScreen(TAG)
  todo, head, planned, lit, relight, rest, reports, speed, lines, last = {}, 1, nil, {}, nil, 0, 0, nil, 0, nil
  enter("collision")
  log("I", TAG, string.format("%d near squares, %d collision models, detail %.2f; lists read in %.0f ms", #near, #solids,
    detail, clock:stop()))
end

local function figure(name)
  return tonumber(VariableRegistry and VariableRegistry.get(name, -1)) or -1
end

-- a line in the log now and then, so that somebody who was not there can see what was slow
local function measure(dt)
  if lines >= LINES or simTimeAuthority.getPause() then return end
  speed = speed or {seconds = 0, longest = 0, still = 0, stills = 0, loading = 0, loadings = 0, cpu = 0, gpu = 0}
  local busy = clocked.created + clocked.deleted > 0
  local s = speed
  s.seconds, s.longest = s.seconds + dt, math.max(s.longest, dt)
  -- dt is the frame before this one
  local kind = s.busy and "loading" or "still"
  s[kind], s[kind .. "s"] = s[kind] + dt, s[kind .. "s"] + 1
  s.busy = busy
  s.cpu, s.gpu = s.cpu + figure("$fps::cpuTime"), s.gpu + figure("$fps::gpuTime")
  if s.seconds < EVERY then return end
  speed = nil
  local here = eye()
  last = last or {x = math.huge, y = 0, times = 0}
  last.times = math.abs(here.x - last.x) + math.abs(here.y - last.y) < MOVE and last.times + 1 or 0
  last.x, last.y = here.x, here.y
  if last.times > 2 then return end
  lines = lines + 1
  local frames = s.loadings + s.stills
  local objects, squares, slots = 0, 0, data.fixed.slots
  for _, u in ipairs(everything()) do
    objects = objects + #u.ids
    if u.slots and #u.ids > 0 then slots = slots + u.slots end
  end
  for _, u in ipairs(near) do
    if #u.ids > 0 then squares = squares + 1 end
  end
  local memory = Engine and Engine.Render and Engine.Render.getMemoryInfo and Engine.Render.getMemoryInfo()
  log("I", TAG, string.format("speed at (%.0f, %.0f): %.1f frames a second, a frame %.1f ms, %.1f ms while loading (%d of %d), longest %.0f; "
    .. "processor %.1f, card %.1f ms; %.0f draws, %.2f M triangles; %d objects, %d squares, %d slots; %.1f GB free on the card",
    here.x, here.y, frames / s.seconds, s.still * 1000 / math.max(1, s.stills), s.loading * 1000 / math.max(1, s.loadings), s.loadings, frames,
    s.longest * 1000, s.cpu / frames, s.gpu / frames, figure("$GFXDeviceStatistics::drawCalls"),
    figure("$GFXDeviceStatistics::polyCount") / 1e6, objects, squares, slots,
    memory and memory.valid and memory.availableBytes / 2 ^ 30 or -1))
end

local function run(dt)
  -- the map of the game looks from kilometres away: what is around the car stays as it is
  if freeroam_bigMapMode and freeroam_bigMapMode.bigMapActive() then return end
  if #data.probes > 0 and not built() then return lost() end
  if dt > SLOW * 4 / 1000 then
    report("frame of %.0f ms after creating %d and deleting %d objects in %.0f ms", dt * 1000, clocked.created,
      clocked.deleted, clocked.ms)
  end
  clocked.created, clocked.deleted, clocked.ms = 0, 0, 0
  local at = eye()
  local gone = planned and math.sqrt((at.x - planned.x) ^ 2 + (at.y - planned.y) ^ 2) or math.huge
  if gone > JUMP then return fill(at) end
  if gone > MOVE then plan(at.x, at.y) end
  rest = rest - dt
  if todo[head] then
    -- the nearest square that is not there in full
    local missing = FAR
    for _, u in ipairs(near) do
      if not u.want or u.off >= missing then break end
      if #u.ids < u.count then missing = u.off end
    end
    local calm = math.max(0, missing - CLOSE) / (FAR - CLOSE)
    if rest <= 0 or calm == 0 then
      work(CALM)
      rest = REST * calm
    end
  end
  measure(dt)
  relightSome(1, dt)
end

local function update(dt)
  if not data then return end
  -- a frame that loaded much is no time that the game had for anything else
  waited = waited + math.min(dt, 0.1)
  if stage == "unload" then
    if waited < WAIT then return end
    loadSolids()
    be:reloadCollision()
    enter("collision")
    asked = true
  elseif stage == "collision" then
    local there = built() or (#data.probes == 0 and waited > PATIENCE)
    if not there then
      if waited > PATIENCE and not asked then
        asked = true
        be:reloadCollision()
      end
      if waited < GIVE_UP then return end
      log("W", TAG, "cannot tell whether the collision is there; a rebuild of it will go unnoticed")
      data.probes = {}
    end
    for _, id in ipairs(solids) do delete(id) end
    solids = {}
    enter("freeing")
  elseif stage == "freeing" then
    if waited < WAIT then return end
    enter("run")
    local vehicle = getPlayerVehicle and getPlayerVehicle(0)
    fill(vehicle and vehicle:getPosition() or eye())
    release()
  else
    run(dt)
  end
end

-- the level ends, or something went wrong: leave nothing held
local function stop()
  release()
  data = nil
end

M.start = start
M.update = update
M.stop = stop
return M
