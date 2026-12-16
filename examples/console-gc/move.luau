-- Compiled on the host into a standalone C ABI function for the native probe.
local function lumen_move(position: number, speed: number): number
    local nextPosition = position + speed
    if nextPosition >= 256 then
        return nextPosition - 256
    end
    return nextPosition
end

return lumen_move
