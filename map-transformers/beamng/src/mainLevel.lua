-- The script of the level. Written by map-transformers/beamng of the Groningen map editor; do not change it here.
-- Starts what loads the map around the camera (art/map/stream.lua), and shows names of neighbourhoods on the big map (labels.json).

local M = {}

local home, areas -- folder of this level, and what labels.json in it names
local stream

local function folder(path)
  return ((path or ""):gsub("^/", ""):match("^(.*/)"))
end

local function stopStream()
  if stream then pcall(stream.stop) end
  stream = nil
end

local function onClientPreStartMission(levelPath)
  stopStream()
  home, areas = folder(levelPath), nil
end

local function guarded(f, ...)
  local ok, err = pcall(f, ...)
  if ok then return end
  log("E", "map_stream", tostring(err))
  stopStream() -- rather than the same error every frame
end

local function onClientStartMission()
  local file = home and home .. "art/map/stream.lua"
  if stream or not file or not FS:fileExists(file) then return end
  guarded(function()
    stream = dofile("/" .. file)
    stream.start(home)
  end)
end

local function onUpdate(dtReal)
  -- The script can outlive its level: never load into another one's.
  if not stream or folder(getMissionFilename()) ~= home then return end
  guarded(stream.update, dtReal)
end

local function read()
  local found = {}
  for _, label in ipairs(jsonReadFile(home .. "labels.json") or {}) do
    local around = label.area and label.area.around
    if around and #around > 2 then
      local points, middle = {}, vec3(0, 0, 0)
      for i, p in ipairs(around) do
        points[i] = vec3(p[1], p[2], p[3])
        middle = middle + points[i]
      end
      table.insert(found, {name = label.name, middle = middle * (1 / #points)})
    end
  end
  return found
end

local function onCameraPreRender(camData)
  if not (freeroam_bigMapMode and freeroam_bigMapMode.bigMapActive()) then return end
  if not home or folder(getMissionFilename()) ~= home then return end
  areas = areas or read()

  local eye = camData.res.pos
  local white, ground = ColorF(1, 1, 1, 1), ColorI(20, 20, 20, 150)
  for _, area in ipairs(areas) do
    -- a fifth of the way from the eye: the same place on the screen, and no building in front of it
    debugDrawer:drawTextAdvanced(eye + (area.middle - eye) * 0.2, String(area.name), white, true, false, ground)
  end
end

M.onClientPreStartMission = onClientPreStartMission
M.onClientStartMission = onClientStartMission
M.onClientEndMission = stopStream
M.onUpdate = onUpdate
M.onCameraPreRender = onCameraPreRender

return M
