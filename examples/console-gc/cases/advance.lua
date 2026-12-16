local function lumen_move(position, speed)
    local x = position + speed
    if x >= 256 then
        x = x - 256
    end
    return x
end

return lumen_move
