-- groningen-map-editor: loads the map by distance. Export writes this file over; do not change it.
-- The game cannot hold all of a large map at once. stream.json has what left the level file, in units: the objects of one
-- square, small things apart from the rest. Units are loaded nearest first until the budget is full, and removed when
-- others are nearer. A unit with larger things has a model of how it looks from far away, which the level file holds and
-- which is hidden while the unit is loaded.
-- settings/agentic_stream.json in the user folder of the game can hold {"detail": 0.6} to load less, for a slower computer.
--
-- What cars hit of those objects is never rebuilt while driving, which would freeze the game. It is in meshes of its own.
-- The game builds its collision from them when the level starts, and keeps it when they are deleted, which frees their
-- memory for the models. Only then is anything streamed. When something else rebuilds the collision later, as missions
-- do, the meshes are loaded once more.

local M = {}

local data, units, order, group
local queue, head = {}, 1
local planned      -- where the last plan was made
local solids = {}  -- ids of the collision meshes while they are loaded
local stage        -- "unload", "collision", "freeing", then "run"
local waited = 0   -- seconds in this stage
local asked        -- the collision was asked to be rebuilt in this stage
local paused       -- the simulation was paused here
local screen       -- the loading screen is held here

local HOME = "agentic_stream_loaded" -- the folder of the scene tree for what is loaded
local TAG = "agentic_stream"
local MOVE = 20      -- metres that the camera goes before the next plan
local CALM = 3       -- milliseconds a frame for creating and deleting
local URGENT = 10    -- the same while something is missing nearer than NEAR
local NEAR = 100
local WAIT = 5       -- seconds until the game has freed the memory of what was deleted
local PATIENCE = 2   -- seconds for the game to build collision before it is asked to
local GIVE_UP = 20
local SLOW = 25      -- milliseconds: what takes longer to create, or a frame of four times this, goes in the log
local reports = 0    -- of those, of which there are not more than REPORTS
local REPORTS = 60
local done = {created = 0, deleted = 0, ms = 0} -- in the last frame

local function report(message)
  if reports >= REPORTS then return end
  reports = reports + 1
  log("I", TAG, message)
end

-- the far view of a unit, shown while the unit is not there
local function show(u, shown)
  if not u.farId or u.shown == shown then return end
  local object = scenetree.findObjectById(u.farId)
  if object then object:setHidden(not shown) end
  u.shown = shown
end

local function off(u, x, y)
  local b = u.box
  local dx = math.max(b[1] - x, 0, x - b[3])
  local dy = math.max(b[2] - y, 0, y - b[4])
  return math.sqrt(dx * dx + dy * dy)
end

local function plan(x, y)
  planned = {x, y}
  for _, u in ipairs(units) do
    u.off = off(u, x, y)
    -- what is loaded counts as a little nearer, so that nothing comes and goes at the edge
    u.rank = u.off * u.weight
    if u.want then u.rank = u.rank * 0.85 - 5 end
  end
  table.sort(order, function(a, b)
    if a.rank ~= b.rank then return a.rank < b.rank end
    return a.index < b.index
  end)

  local triangles, slots = data.fixed.triangles, data.fixed.slots
  local seen, full = {}, false
  for _, u in ipairs(order) do
    if not full then
      local more, moreSlots = 0, 0
      for _, i in ipairs(u.shapes) do
        if not seen[i] then
          local cost = data.shapes[i + 1]
          more, moreSlots = more + cost[1], moreSlots + cost[2]
        end
      end
      if triangles + more > data.budget.triangles or slots + moreSlots > data.budget.slots then
        full = true
      else
        triangles, slots = triangles + more, slots + moreSlots
        for _, i in ipairs(u.shapes) do seen[i] = true end
      end
    end
    u.want = not full
  end

  -- removals first: they make the room
  queue, head = {}, 1
  for _, u in ipairs(order) do
    if not u.want and #u.ids > 0 then queue[#queue + 1] = u end
  end
  for _, u in ipairs(order) do
    if u.want and #u.ids < u.count then queue[#queue + 1] = u end
  end
end

-- as the game loads a line of a level file. It reads the text in place and writes into it: a text is used only once.
local function make(text)
  local id = Sim.deserializeObjectFromText(text, true, true)
  local object = id and scenetree.findObjectById(id)
  if not object then return false end
  object.canSave = false
  return id
end

local function delete(id)
  local object = id and scenetree.findObjectById(id)
  if object then object:delete() end
end

-- the next object of a unit, from its line. u.next[n] is where line n begins.
local function create(u)
  local n = #u.ids + 1
  local from = u.next[n]
  local to = string.find(u.lines, "\n", from, true)
  local text = string.sub(u.lines, from, to - 1)
  u.next[n + 1] = to + 1
  local shape = string.match(text, '"shapeName":"([^"]*)"')
  local clock = hptimer()
  u.ids[n] = make(text)
  local ms = clock:stop()
  if ms > SLOW then report(string.format("slow: %.0f ms to create %s", ms, tostring(shape))) end
  done.created = done.created + 1
end

-- one object more or less; true when the unit is done
local function step(u)
  if u.want then
    if #u.ids < u.count then create(u) end
    if #u.ids < u.count then return false end
    show(u, false)
    return true
  end
  show(u, true)
  if #u.ids > 0 then
    delete(table.remove(u.ids))
    done.deleted = done.deleted + 1
  end
  return #u.ids == 0
end

local function work(budget)
  local clock = hptimer()
  while queue[head] do
    if step(queue[head]) then head = head + 1 end
    if budget and clock:stop() > budget then break end
  end
  done.ms = clock:stop()
end

local function loadSolids()
  solids = {}
  for _, o in ipairs(data.solids) do
    local fields = {}
    for k, v in pairs(o) do fields[k] = v end
    fields.persistentId = nil
    fields.__parent = HOME -- without a folder the loader complains about every object
    local id = make(jsonEncode(fields))
    if id then solids[#solids + 1] = id end
  end
end

-- whether cars hit the meshes: a ray from just above a point of one ends on it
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

-- the first load, and the one after the collision was restored: all that is near at once
local function fill()
  local clock = hptimer()
  local vehicle = not planned and getPlayerVehicle and getPlayerVehicle(0)
  local at = vehicle and vehicle:getPosition() or eye()
  plan(at.x, at.y)
  work(nil)
  local loaded, failed = 0, 0
  for _, u in ipairs(units) do
    for _, id in ipairs(u.ids) do
      if id then loaded = loaded + 1 else failed = failed + 1 end
    end
  end
  log("I", TAG, string.format("%d objects near (%.0f, %.0f) loaded after %.0f ms", loaded, at.x, at.y, clock:stop()))
  if failed > 0 then log("E", TAG, failed .. " objects could not be created") end
end

local function lost()
  log("I", TAG, "the collision was rebuilt without the map's meshes: loading them again")
  if ui_message then ui_message("Restoring the collision of the map…", 15) end
  if not simTimeAuthority.getPause() then
    paused = true
    simTimeAuthority.pause(true)
  end
  for _, u in ipairs(units) do
    while #u.ids > 0 do delete(table.remove(u.ids)) end
    u.want = false
    show(u, true)
  end
  queue, head, planned = {}, 1, nil
  enter("unload")
end

local function start(home)
  local clock = hptimer()
  data = jsonReadFile(home .. "art/agentic_stream/stream.json")
  if not data then
    log("E", TAG, "stream.json cannot be read: most of the map is missing")
    return
  end
  local settings = jsonReadFile("settings/agentic_stream.json")
  local detail = math.max(0.3, math.min(1.2, tonumber(settings and settings.detail) or 1))
  data.budget.triangles = data.budget.triangles * detail
  data.budget.slots = data.budget.slots * detail
  units, order = data.units, {}
  for i, u in ipairs(units) do
    u.index, u.ids, u.next, u.want = i, {}, {1}, false
    u.shown, u.farId = true, nil
    local far = u.far and scenetree.findObject(u.far)
    if far then u.farId = far:getID() end
    order[i] = u
  end
  group = createObject("SimGroup")
  group:registerObject(HOME)
  group.canSave = false
  if scenetree.MissionGroup then scenetree.MissionGroup:addObject(group) end
  -- the level file has the collision meshes
  solids = {}
  for _, o in ipairs(data.solids) do
    local object = scenetree.findObject(o.name)
    if object then solids[#solids + 1] = object:getID() end
  end
  screen = true
  core_gamestate.requestEnterLoadingScreen(TAG)
  planned, queue, head = nil, {}, 1
  enter("collision")
  reports = 0
  log("I", TAG, string.format("loading by distance: %d units, %d collision meshes, detail %.2f; data read in %.0f ms",
    #units, #solids, detail, clock:stop()))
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
    fill()
    release()
  else
    if #data.probes > 0 and not built() then return lost() end
    -- what the frame before this one did, when that frame was long
    if dt > SLOW * 4 / 1000 then
      report(string.format("frame of %.0f ms after creating %d and deleting %d objects in %.0f ms",
        dt * 1000, done.created, done.deleted, done.ms))
    end
    done.created, done.deleted, done.ms = 0, 0, 0
    local at = eye()
    if not planned or (at.x - planned[1]) ^ 2 + (at.y - planned[2]) ^ 2 > MOVE * MOVE then
      plan(at.x, at.y)
    end
    local u = queue[head]
    if u then work(u.want and u.off < NEAR and URGENT or CALM) end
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
