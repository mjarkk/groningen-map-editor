-- The part of the game's engine that stream.lua uses, for the test in game.rs. Time is what things are known to cost.

T = {now = 0, objects = {}, names = {}, next = 100, meshes = {}, slots = 0, peak = 0, made = 0, errors = {}, hit = {},
  cold = 0, night = false, eye = {x = 0, y = 0, z = 50}, screen = 0, paused = false, rebuilt = 0}

function log(level, tag, text)
  T.print(level .. " " .. text)
  if level == "E" then table.insert(T.errors, text) end
end

local Vec = {}
Vec.__index = Vec
function vec3(x, y, z) return setmetatable({x = x, y = y, z = z}, Vec) end

local function hold(shape, by)
  if not shape then return end
  local m = T.meshes[shape]
  if not m then
    m = {used = 0, slots = T.slotsOf(shape)}
    T.meshes[shape] = m
    T.now = T.now + 6 + 1.1 * m.slots
  end
  if m.used == 0 and by > 0 then T.slots = T.slots + m.slots end
  m.used = m.used + by
  if m.used == 0 then
    T.slots = T.slots - m.slots
    T.meshes[shape] = nil
    T.now = T.now + 0.15
  end
  T.peak = math.max(T.peak, T.slots)
end

local Object = {}
Object.__index = Object
function Object:delete()
  assert(T.objects[self.id], "deleted twice")
  T.objects[self.id] = nil
  T.changed = true
  if self.name then T.names[self.name] = nil end
  hold(self.shapeName, -1)
  -- 31 Dec 2026: 64,000 copies went in 126 frames of 2.5 ms
  T.now = T.now + 0.005
end
function Object:setHidden(h) self.hidden = h end
function Object:getID() return self.id end
function Object:setField(name, _, value) self[name] = value end
function Object:updateInstanceRenderData() end
function Object:registerObject(name) self.name = name T.names[name] = self end
function Object:addObject() end

function T.create(text)
  local o = setmetatable(jsonDecode(text), Object)
  T.next = T.next + 1
  o.id = T.next
  if o.class == "TSStatic" then assert(o.shapeName, "no shape") end
  T.objects[o.id] = o
  if o.name then T.names[o.name] = o end
  if o.shapeName and string.find(o.shapeName, "props/", 1, true) and o.position[3] > -800 and not T.meshes[o.shapeName] then
    T.cold = T.cold + 1
  end
  hold(o.shapeName, 1)
  T.now = T.now + 0.03
  T.made = T.made + 1
  T.changed = true
  return o
end

Sim = {deserializeObjectFromText = function(text) return T.create(text).id end}
scenetree = setmetatable({
  findObjectById = function(id) return T.objects[id] end,
  findObject = function(name) return T.names[name] end,
}, {__index = function(_, name) return T.names[name] end})
function createObject() return setmetatable({}, Object) end

function hptimer()
  local from = T.now
  return {stop = function() T.now = T.now + 0.001 return T.now - from end}
end

local function rebuild()
  T.hit = {}
  T.rebuilt = T.rebuilt + 1
  for _, o in pairs(T.objects) do
    if o.collisionType == "Collision Mesh" and o.shapeName and string.find(o.shapeName, "/solid/", 1, true) then
      T.hit[#T.hit + 1] = o
    end
  end
end
T.rebuild = rebuild
be = {reloadCollision = function() T.ask = true end}
-- the probes of all solids answer when all solids were there
function castRayStatic(_, _, far) return #T.hit > 0 and #T.hit == T.solids and 0.5 or far end

VariableRegistry = {get = function(name) return name == "$fps::gpuTime" and "7.5" or "5.1" end}
Engine = {Render = {getMemoryInfo = function() return {valid = true, availableBytes = 3 * 2 ^ 30} end}}
core_camera = {getPosition = function() return vec3(T.eye.x, T.eye.y, T.eye.z) end}
core_environment = {getLightState = function() return {isNight = T.night} end}
core_gamestate = {
  requestEnterLoadingScreen = function() T.screen = T.screen + 1 end,
  requestExitLoadingScreen = function() T.screen = T.screen - 1 end,
}
simTimeAuthority = {pause = function(p) T.paused = p end, getPause = function() return T.paused end}

function T.frame(dt)
  if T.ask then T.ask = false rebuild() end
  local before = T.now
  T.changed = false
  T.stream.update(dt)
  return T.now - before, T.changed
end

-- What is seen of every square: nothing, or two views in the same place, is a fault.
function T.look(data)
  local holes, double, state = 0, 0, {}
  local function shown(u)
    if #u.ids == 0 or #u.ids < u.count then return false end
    local hidden = 0
    for _, id in ipairs(u.ids) do
      assert(T.objects[id], "an object is gone")
      if T.objects[id].hidden then hidden = hidden + 1 end
    end
    assert(hidden == 0 or hidden == #u.ids, "half of a view")
    return hidden == 0
  end
  for _, c in ipairs(data.coarse) do
    do
      local far = shown(c)
      for _, m in ipairs(c.middle) do
        local middle, near = shown(m), m.near and not m.near.leaving and #m.near.ids >= m.near.count
        if not far and not middle and not near then holes = holes + 1 end
        if (far and middle) or (middle and near) or (far and near) then double = double + 1 end
      end
    end
  end
  return holes, double
end

-- Loaded copies, those among them that are not wanted here any more, and those that are still to come.
function T.left(data)
  local all, left, missing = 0, 0, 0
  for _, class in ipairs(data.classes) do
    for _, u in ipairs(class.units) do
      all = all + #u.ids
      if u.want then missing = missing + u.count - #u.ids else left = left + #u.ids end
    end
  end
  return all, left, missing
end

function T.lights()
  local wrong = 0
  for _, o in pairs(T.objects) do
    if o.nightEmissive == "1" and o.nightEmissiveColor and o.position[3] > -800 then
      local on = o.instanceColor ~= "0 0 0 1" and type(o.instanceColor) == "string"
      if on ~= T.night then wrong = wrong + 1 end
    end
  end
  return wrong
end
