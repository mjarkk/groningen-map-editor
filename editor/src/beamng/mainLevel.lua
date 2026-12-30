-- groningen-map-editor: what the program adds to a level. Export writes this file over; do not change it.
-- Names and outlines of areas on the big map, from labels.json beside it; nothing of them is drawn while driving.
-- And for a map too large to load at once, the script that loads it by distance (art/agentic_stream).

local M = {}

local home, areas -- folder of this level, and what labels.json in it names
local stream -- loads the map by distance, when the export split it up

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

local function onClientStartMission()
  local file = home and home .. "art/agentic_stream/stream.lua"
  if stream or not file or not FS:fileExists(file) then return end
  local ok, err = pcall(function()
    stream = dofile("/" .. file)
    stream.start(home)
  end)
  if not ok then
    log("E", "agentic_stream", tostring(err))
    stopStream()
  end
end

local function onUpdate(dtReal)
  -- The script can outlive its level: never load into another one's.
  if not stream or folder(getMissionFilename()) ~= home then return end
  local ok, err = pcall(stream.update, dtReal)
  if not ok then
    log("E", "agentic_stream", tostring(err))
    stopStream() -- rather than the same error every frame
  end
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
      table.insert(found, {name = label.name, points = points, middle = middle * (1 / #points)})
    end
  end
  return found
end

local function onCameraPreRender(camData)
  if not (freeroam_bigMapMode and freeroam_bigMapMode.bigMapActive()) then return end
  -- The script can outlive its level: never draw on another one's map.
  if not home or folder(getMissionFilename()) ~= home then return end
  areas = areas or read()

  local eye = camData.res.pos
  local thick = math.rad(camData.res.fov) * 0.0012
  -- A fifth of the way from the eye: the same place on the screen, and no building in front of it.
  local function near(p) return eye + (p - eye) * 0.2 end

  local line = ColorF(1, 0.55, 0.05, 0.9)
  local white, ground = ColorF(1, 1, 1, 1), ColorI(120, 60, 0, 200)
  for _, area in ipairs(areas) do
    local last = near(area.points[#area.points])
    for _, p in ipairs(area.points) do
      local point = near(p)
      debugDrawer:drawCylinder(last, point, (point - eye):length() * thick, line)
      last = point
    end
    debugDrawer:drawTextAdvanced(near(area.middle), String(area.name), white, true, false, ground)
  end
end

M.onClientPreStartMission = onClientPreStartMission
M.onClientStartMission = onClientStartMission
M.onClientEndMission = stopStream
M.onUpdate = onUpdate
M.onCameraPreRender = onCameraPreRender

return M
