--!nocheck
-- The library functions that call back into the script, written in Lua so that a coroutine can
-- yield across the callback. Each calls the native whenever there is nothing to call back.
local raw_sort, raw_gsub, raw_tostring, raw_print, tostring_metamethod,
    type, error, select, find, sub, byte, floor, concat, pack, unpack, isfrozen, raw_xpcall = ...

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

local function sort_step(t, comp, pivot, at, step, last)
    at += step
    while true do
        local value = t[at]
        local before
        if step > 0 then
            before = comp(value, pivot)
        else
            before = comp(pivot, value)
        end
        if not before then
            return at
        end
        if at * step >= last * step then
            error("invalid order function for sorting", 0)
        end
        at += step
    end
end

-- The quicksort of Lua 5.2: the order of equal values, and of all of them after a comparator that
-- contradicts itself, depends on which ones it compares.
local function sort_range(t, comp, low, high)
    while low < high do
        local a, c = t[low], t[high]
        if comp(c, a) then
            t[low], t[high] = c, a
        end
        if high - low == 1 then
            break
        end
        local middle = (low + high) // 2
        local b, first = t[middle], t[low]
        if comp(b, first) then
            t[middle], t[low] = first, b
        else
            local last = t[high]
            if comp(last, b) then
                t[middle], t[high] = last, b
            end
        end
        if high - low == 2 then
            break
        end
        local pivot = t[middle]
        t[middle], t[high - 1] = t[high - 1], pivot
        local i, j = low, high - 1
        while true do
            i = sort_step(t, comp, pivot, i, 1, high)
            j = sort_step(t, comp, pivot, j, -1, low)
            if j < i then
                break
            end
            t[i], t[j] = t[j], t[i]
        end
        t[high - 1], t[i] = t[i], t[high - 1]
        if i - low < high - i then
            sort_range(t, comp, low, i - 1)
            low = i + 1
        else
            sort_range(t, comp, i + 1, high)
            high = i - 1
        end
    end
end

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
    sort_range(t, comp, 1, n)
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
    -- `find` searches for such a pattern as plain text, while `gsub` never matches it.
    if find(pattern, ")", 1, true) and not find(pattern, "[%^%$%*%+%?%.%(%[%%%-]") then
        return raw_gsub(...)
    end
    max = if max == nil or max < 0 then #s + 1 else floor(max)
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

-- What the functions of `table` do with a table that has a metatable. Their arguments were checked.
local through_metamethods = {}

local function length(t)
    local n = #t
    if n > 0x7fffffff then
        error("object length is not an integer in range", 3)
    end
    return floor(n)
end

function through_metamethods.insert(t, value, position)
    local n = length(t)
    if position == nil then
        t[n + 1] = value
        return
    end
    if position < 1 or position > n + 1 then
        error("invalid argument #2 to 'insert' (position out of bounds)", 2)
    end
    for i = n, position, -1 do
        t[i + 1] = t[i]
    end
    t[position] = value
end

function through_metamethods.remove(t, position)
    local n = length(t)
    local at = if position == nil then n else position
    if at ~= n and (at < 1 or at > n + 1) then
        error("invalid argument #1 to 'remove' (position out of bounds)", 2)
    end
    local value = t[at]
    if at < 1 or at > n then
        if value ~= nil then
            t[at] = nil
        end
        return value
    end
    for i = at, n - 1 do
        t[i] = t[i + 1]
    end
    t[n] = nil
    return value
end

-- The elements to join, up to one that is missing, and where they end.
function through_metamethods.texts(t, first, last)
    last = if last == nil then length(t) else last
    local texts = {}
    for i = first, last do
        local value = t[i]
        if value == nil then
            break
        end
        texts[i] = value
    end
    return texts, last
end

function through_metamethods.unpack(t, first, last)
    first = if first == nil then 1 else first
    last = if last == nil then length(t) else last
    if last - first >= 7999 then
        error("too many results to unpack", 2)
    end
    local values = {}
    for i = first, last do
        values[i] = t[i]
    end
    return unpack(values, first, last)
end

function through_metamethods.move(source, target, first, last, to, forward)
    if forward then
        for i = first, last do
            target[to + i - first] = source[i]
        end
    else
        for i = last, first, -1 do
            target[to + i - first] = source[i]
        end
    end
end

function through_metamethods.sort(t)
    sort_range(t, function(a, b)
        return a < b
    end, 1, length(t))
end

-- A handler may be any value; calling one that is no function is an error inside the handler.
local function xpcall(...)
    local f, handler = ...
    if type(handler) == "function" or select("#", ...) < 2 then
        return raw_xpcall(...)
    end
    return raw_xpcall(f, function()
        handler()
    end, select(3, ...))
end

return { tostring = tostring, print = print, sort = sort, gsub = gsub, xpcall = xpcall,
    through_metamethods = through_metamethods }
