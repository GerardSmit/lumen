--!nocheck
-- The library functions that call back into the script, written in Lua so that a coroutine can
-- yield across the callback. Each calls the native whenever there is nothing to call back.
local raw_sort, raw_gsub, raw_tostring, raw_print, tostring_metamethod,
    type, error, select, find, sub, byte, floor, concat, pack, unpack, isfrozen = ...

local function tostring(...)
    if select("#", ...) == 0 then
        return raw_tostring()
    end
    local v = ...
    local metamethod = tostring_metamethod(v)
    if metamethod == nil then
        return raw_tostring(v)
    end
    local s = metamethod(v)
    local kind = type(s)
    if kind == "string" then
        return s
    elseif kind == "number" then
        return raw_tostring(s)
    end
    error("'__tostring' must return a string", 2)
end

local function print(...)
    local args = pack(...)
    for i = 1, args.n do
        if tostring_metamethod(args[i]) ~= nil then
            args[i] = tostring(args[i])
        end
    end
    raw_print(unpack(args, 1, args.n))
end

-- A bottom-up merge sort: it ends whatever the comparator answers.
local function sort(...)
    local t, comp = ...
    if type(t) ~= "table" or type(comp) ~= "function" then
        return raw_sort(...)
    end
    if isfrozen(t) then
        error("attempt to modify a readonly table", 2)
    end
    local n = #t
    if n >= 0x4000000 then
        error("array too big", 2)
    end
    local from, to = {}, {}
    for i = 1, n do
        from[i] = t[i]
    end
    local width = 1
    while width < n do
        local low = 1
        while low <= n do
            local middle, high = low + width, low + 2 * width
            if middle > n + 1 then
                middle = n + 1
            end
            if high > n + 1 then
                high = n + 1
            end
            local i, j = low, middle
            for k = low, high - 1 do
                if i < middle and (j >= high or not comp(from[j], from[i])) then
                    to[k] = from[i]
                    i += 1
                else
                    to[k] = from[j]
                    j += 1
                end
            end
            low = high
        end
        from, to = to, from
        width *= 2
    end
    for i = 1, n do
        t[i] = from[i]
    end
end

local function gsub(...)
    local s, pattern, repl, max = ...
    if type(s) == "number" then
        s = raw_tostring(s)
    end
    if type(repl) ~= "function" or type(s) ~= "string" or type(pattern) ~= "string"
        or (max ~= nil and type(max) ~= "number") then
        return raw_gsub(...)
    end
    max = if max == nil then #s + 1 else floor(max)
    local anchored = byte(pattern, 1) == 94
    local out, n = {}, 0
    local position, count = 1, 0
    while count < max do
        local found = pack(find(s, pattern, position))
        local first, last = found[1], found[2]
        if first == nil then
            break
        end
        count += 1
        n += 1
        out[n] = sub(s, position, first - 1)
        local value
        if found.n > 2 then
            value = repl(unpack(found, 3, found.n))
        else
            value = repl(sub(s, first, last))
        end
        n += 1
        if not value then
            out[n] = sub(s, first, last)
        elseif type(value) == "string" then
            out[n] = value
        elseif type(value) == "number" then
            out[n] = raw_tostring(value)
        else
            error("invalid replacement value (a " .. type(value) .. ")", 2)
        end
        if last >= first then
            position = last + 1
        elseif first <= #s then
            n += 1
            out[n] = sub(s, first, first)
            position = first + 1
        else
            position = first
            break
        end
        if anchored then
            break
        end
    end
    n += 1
    out[n] = sub(s, position)
    return concat(out), count
end

return { tostring = tostring, print = print, sort = sort, gsub = gsub }
