-- Map Builder: terrain and parts helpers behind the map_* MCP tools. Runs in
-- the edit DataModel like run_luau. Every handler takes the tool's arguments
-- as a table and returns a table that becomes the tool's JSON answer.
local Map = {}
local T = workspace.Terrain

local function mat(name, default)
	local n = name or default
	local ok, m = pcall(function() return Enum.Material[n] end)
	if not ok or m == nil then
		error("unknown material \"" .. tostring(n) .. "\" (use names like Grass, Sand, Rock, Snow, Water, Mud, Ground, Slate, Air)")
	end
	return m
end

local function v3(a, default)
	if type(a) == "table" and #a >= 3 then
		return Vector3.new(a[1], a[2], a[3])
	end
	return default
end

local function num(x, default, lo, hi)
	local n = tonumber(x) or default
	if lo and n < lo then n = lo end
	if hi and n > hi then n = hi end
	return n
end

-- A repeatable pseudo-random number in [-1, 1].
local function jitter(seed, i)
	local s = math.sin(seed * 12.9898 + i * 78.233) * 43758.5453
	return (s - math.floor(s)) * 2 - 1
end

local function mapFolder()
	local f = workspace:FindFirstChild("Map")
	if not f then
		f = Instance.new("Folder")
		f.Name = "Map"
		f.Parent = workspace
	end
	return f
end

local function ground(x, z, fallback)
	local ok, hit = pcall(function()
		return workspace:Raycast(Vector3.new(x, 2000, z), Vector3.new(0, -4000, 0))
	end)
	if ok and hit then
		return hit.Position.Y
	end
	return fallback
end

function Map.fill(a)
	local shape = a.shape or "block"
	local m = mat(a.material, "Grass")
	local p = v3(a.position, Vector3.new(0, 0, 0))
	if shape == "ball" then
		T:FillBall(p, num(a.radius, 20, 0.5, 2000), m)
	elseif shape == "cylinder" then
		T:FillCylinder(CFrame.new(p), num(a.height, 10, 0.5, 2000), num(a.radius, 20, 0.5, 2000), m)
	elseif shape == "wedge" then
		T:FillWedge(CFrame.new(p), v3(a.size, Vector3.new(20, 10, 20)), m)
	elseif shape == "block" then
		T:FillBlock(CFrame.new(p), v3(a.size, Vector3.new(20, 10, 20)), m)
	else
		error("shape must be block, ball, cylinder or wedge")
	end
	return { ok = true, shape = shape, material = m.Name }
end

function Map.clear()
	T:Clear()
	return { ok = true }
end

function Map.island(a)
	local c = v3(a.center, Vector3.new(0, 0, 0))
	local r = num(a.radius, 120, 10, 1500)
	local h = num(a.height, 14, 2, 300)
	local seed = num(a.seed, 1)
	local top = mat(a.material, "Grass")
	local beach = mat(a.beach, "Sand")
	local base = mat(a.base_material, "Rock")
	local depth = num(a.depth, math.max(20, h * 2), 4, 500)
	-- c.Y is the sea level; the island rises from a rocky cone below it.
	local layers = math.max(5, math.floor(depth / 4))
	local dz = depth / layers
	for i = 0, layers - 1 do
		local t = i / layers
		local rad = r * (0.45 + 0.55 * t) * (1 + jitter(seed, i) * 0.04)
		T:FillCylinder(CFrame.new(c.X, c.Y - depth + (i + 0.5) * dz, c.Z), dz + 0.6, rad, base)
	end
	-- Sand shelf, then the grassy hill.
	T:FillCylinder(CFrame.new(c.X, c.Y + 1, c.Z), 4, r, beach)
	local hill = math.max(4, math.floor(h / 2))
	local dh = h / hill
	for j = 0, hill - 1 do
		local t = j / hill
		local rad = r * 0.86 * (1 - t ^ 1.6) + 2
		T:FillCylinder(CFrame.new(c.X, c.Y + 1.5 + (j + 0.5) * dh, c.Z), dh + 0.6, rad, top)
	end
	-- Lumps so the outline isn't a perfect circle.
	for k = 1, 7 do
		local ang = (k / 7) * math.pi * 2 + jitter(seed, k) * 0.4
		local dist = r * (0.35 + 0.4 * math.abs(jitter(seed, k + 20)))
		local br = r * (0.18 + 0.1 * math.abs(jitter(seed, k + 40)))
		T:FillBall(Vector3.new(c.X + math.cos(ang) * dist, c.Y + h * 0.35, c.Z + math.sin(ang) * dist), br, top)
	end
	if a.ocean then
		local size = num(a.ocean_size, r * 4, r * 2, 8000)
		T:FillBlock(CFrame.new(c.X, c.Y - 6, c.Z), Vector3.new(size, 12, size), mat("Water"))
		T:FillCylinder(CFrame.new(c.X, c.Y + 1, c.Z), 4, r, beach)
	end
	return { ok = true, center = { c.X, c.Y, c.Z }, radius = r, height = h, sea_level = c.Y }
end

function Map.mountain(a)
	local c = v3(a.center, Vector3.new(0, 0, 0))
	local r = num(a.base_radius, 150, 10, 2000)
	local h = num(a.height, 180, 10, 2000)
	local seed = num(a.seed, 1)
	local lower = mat(a.base_material, "Grass")
	local mid = mat(a.material, "Rock")
	local cap = mat(a.snow_material, "Snow")
	local snow = a.snow ~= false
	local n = math.max(10, math.floor(h / 3))
	local dh = h / n
	for i = 0, n - 1 do
		local t = i / n
		local rad = r * (1 - t) ^ 1.15 * (1 + jitter(seed, i) * 0.06) + 1
		local m = mid
		if t < 0.25 then m = lower elseif snow and t > 0.72 then m = cap end
		T:FillCylinder(CFrame.new(c.X, c.Y + (i + 0.5) * dh, c.Z), dh + 0.8, rad, m)
	end
	-- Shoulders and spurs at the foot.
	for k = 1, 6 do
		local ang = (k / 6) * math.pi * 2 + jitter(seed, k) * 0.5
		local dist = r * (0.35 + 0.25 * math.abs(jitter(seed, k + 9)))
		local br = r * (0.22 + 0.1 * math.abs(jitter(seed, k + 31)))
		T:FillBall(Vector3.new(c.X + math.cos(ang) * dist, c.Y + br * 0.3, c.Z + math.sin(ang) * dist), br, mid)
	end
	return { ok = true, center = { c.X, c.Y, c.Z }, peak_y = c.Y + h }
end

function Map.lake(a)
	local c = v3(a.center, Vector3.new(0, 0, 0))
	local r = num(a.radius, 60, 5, 1500)
	local d = num(a.depth, 14, 2, 200)
	local bed = mat(a.bed_material, "Sand")
	-- c.Y is the ground level at the lake: carve down, lay a bed, fill with water.
	T:FillCylinder(CFrame.new(c.X, c.Y - d / 2 + 0.5, c.Z), d + 1, r, mat("Air"))
	T:FillCylinder(CFrame.new(c.X, c.Y - d + 1, c.Z), 2, r, bed)
	T:FillCylinder(CFrame.new(c.X, c.Y - d / 2 - 0.15 * d / 2, c.Z), d * 0.85 - 1, r - 0.5, mat("Water"))
	return { ok = true, center = { c.X, c.Y, c.Z }, radius = r, water_surface_y = c.Y - 0.15 * d }
end

function Map.river(a)
	local pts = a.points
	if type(pts) ~= "table" or #pts < 2 then
		error("\"points\" needs at least two [x, y, z] points along the river")
	end
	local w = num(a.width, 24, 4, 400)
	local d = num(a.depth, 10, 2, 100)
	local list = {}
	for i, p in ipairs(pts) do
		list[i] = v3(p, nil)
		if not list[i] then error("point " .. i .. " must be [x, y, z]") end
	end
	local segs = 0
	for i = 1, #list - 1 do
		local p1, p2 = list[i], list[i + 1]
		local len = (p2 - p1).Magnitude
		if len > 0.5 then
			local mid = (p1 + p2) / 2
			local look = Vector3.new(p2.X, mid.Y, p2.Z)
			local cfAir = CFrame.lookAt(mid - Vector3.new(0, d / 2 - 0.5, 0), look - Vector3.new(0, d / 2 - 0.5, 0))
			T:FillBlock(cfAir, Vector3.new(w, d + 1, len + w * 0.5), mat("Air"))
			local cfBed = CFrame.lookAt(mid - Vector3.new(0, d - 1, 0), look - Vector3.new(0, d - 1, 0))
			T:FillBlock(cfBed, Vector3.new(w, 2, len + w * 0.5), mat("Sand"))
			local cfWater = CFrame.lookAt(mid - Vector3.new(0, d * 0.5 + 0.1 * d, 0), look - Vector3.new(0, d * 0.5 + 0.1 * d, 0))
			T:FillBlock(cfWater, Vector3.new(w - 1, d * 0.8 - 1, len + w * 0.5), mat("Water"))
			segs += 1
		end
	end
	-- Round the bends.
	for i = 2, #list - 1 do
		local p = list[i]
		T:FillBall(p - Vector3.new(0, d / 2, 0), w / 2, mat("Air"))
		T:FillBall(p - Vector3.new(0, d * 0.55, 0), w / 2 - 0.5, mat("Water"))
	end
	return { ok = true, segments = segs, width = w, depth = d }
end

function Map.road(a)
	local pts = a.points
	if type(pts) ~= "table" or #pts < 2 then
		error("\"points\" needs at least two [x, y, z] points along the road")
	end
	local w = num(a.width, 14, 2, 200)
	local m = mat(a.material, "Asphalt")
	local follow = a.follow_terrain ~= false
	local folder = Instance.new("Folder")
	folder.Name = a.name or "Road"
	folder.Parent = mapFolder()
	local list = {}
	for i, p in ipairs(pts) do
		local v = v3(p, nil)
		if not v then error("point " .. i .. " must be [x, y, z]") end
		if follow then v = Vector3.new(v.X, ground(v.X, v.Z, v.Y), v.Z) end
		list[i] = v
	end
	local n = 0
	for i = 1, #list - 1 do
		local p1, p2 = list[i], list[i + 1]
		local len = (p2 - p1).Magnitude
		if len > 0.5 then
			local part = Instance.new("Part")
			part.Name = "Segment" .. i
			part.Anchored = true
			part.Material = m
			part.Color = Color3.fromRGB(a.color and a.color[1] or 60, a.color and a.color[2] or 60, a.color and a.color[3] or 64)
			part.Size = Vector3.new(w, 0.6, len + 0.4)
			part.CFrame = CFrame.lookAt((p1 + p2) / 2 + Vector3.new(0, 0.25, 0), p2 + Vector3.new(0, 0.25, 0))
			part.Parent = folder
			n += 1
		end
	end
	return { ok = true, folder = folder:GetFullName(), segments = n }
end

function Map.bridge(a)
	local p1 = v3(a.from, nil)
	local p2 = v3(a.to, nil)
	if not p1 or not p2 then error("\"from\" and \"to\" must be [x, y, z]") end
	local w = num(a.width, 14, 3, 200)
	local m = mat(a.material, "Wood")
	local rail = num(a.rail_height, 3.5, 0, 20)
	local pillars = num(a.pillar_spacing, 40, 8, 400)
	local folder = Instance.new("Model")
	folder.Name = a.name or "Bridge"
	folder.Parent = mapFolder()
	local len = (p2 - p1).Magnitude
	local mid = (p1 + p2) / 2
	local cf = CFrame.lookAt(mid, p2)
	local deck = Instance.new("Part")
	deck.Name = "Deck"
	deck.Anchored = true
	deck.Material = m
	deck.Size = Vector3.new(w, 1.2, len)
	deck.CFrame = cf
	deck.Parent = folder
	if rail > 0 then
		for _, side in ipairs({ -1, 1 }) do
			local r = Instance.new("Part")
			r.Name = "Rail"
			r.Anchored = true
			r.Material = m
			r.Size = Vector3.new(0.8, rail, len)
			r.CFrame = cf * CFrame.new(side * (w / 2 - 0.4), rail / 2 + 0.6, 0)
			r.Parent = folder
		end
	end
	local count = math.max(1, math.floor(len / pillars))
	for i = 0, count do
		local t = (i + 0.5) / (count + 1)
		local at = p1:Lerp(p2, t)
		local gy = ground(at.X, at.Z, at.Y - 25)
		local height = math.max(2, at.Y - gy)
		for _, side in ipairs({ -1, 1 }) do
			local pil = Instance.new("Part")
			pil.Name = "Pillar"
			pil.Anchored = true
			pil.Material = Enum.Material.Concrete
			pil.Size = Vector3.new(2.5, height, 2.5)
			pil.CFrame = CFrame.lookAt(at, p2) * CFrame.new(side * (w / 2 - 2), -height / 2 - 0.6, 0)
			pil.Parent = folder
		end
	end
	return { ok = true, model = folder:GetFullName(), length = len }
end

-- The ground height on a grid, so a result can be checked without a picture.
function Map.height_map(a)
	local c = v3(a.center, Vector3.new(0, 0, 0))
	local size = num(a.size, 200, 10, 4000)
	local step = num(a.step, math.max(10, size / 10), 2, 1000)
	local rows = {}
	local count = math.floor(size / step)
	if count > 40 then error("too many samples: raise step or lower size (at most 40 x 40)") end
	for iz = 0, count do
		local row = {}
		for ix = 0, count do
			local x = c.X - size / 2 + ix * step
			local z = c.Z - size / 2 + iz * step
			local y = ground(x, z, nil)
			row[#row + 1] = y and math.floor(y * 10 + 0.5) / 10 or false
		end
		rows[#rows + 1] = row
	end
	return { ok = true, origin = { c.X - size / 2, c.Z - size / 2 }, step = step, rows_are_z = true, heights = rows }
end

function Map.call(name, args)
	local f = Map[name]
	if type(f) ~= "function" or name == "call" then
		error("unknown map tool " .. tostring(name))
	end
	return f(args)
end
