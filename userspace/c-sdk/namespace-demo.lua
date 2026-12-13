local ns = require("namespace")
local a,b = ns.new(true), ns.new()
local one,two = a:load("./libphysics.so"),b:load("./libphysics.so")
assert(a:id()~=b:id())
assert(one.simulate(100)==101 and one.simulate(100)==102)
assert(two.simulate(100)==101 and two.simulate(100)==102)
a:close()
assert(not pcall(one.simulate,100))
b:close()
print("independent physics PASS")

for _,lazy in ipairs{false,true} do
    for i=1,2 do
        local old,new=ns.new(lazy),ns.new(lazy)
        local x,y
        if i==1 then x=old:load("./legacy/game.so") end
        y=new:load("./modern/game.so")
        if i==2 then x=old:load("./legacy/game.so") end
        assert(x.simulate(100)==101 and y.simulate(100)==200)
        old:close()
        assert(y.simulate(100)==200)
        new:close()
    end
end
print("conflicting SONAMEs PASS")

local function replace(path)
    local input=assert(io.open(path,"rb"))
    local tmp=assert(io.open("./current/next.so","wb"))
    assert(tmp:write(input:read("a")))
    assert(tmp:close())
    input:close()
    assert(os.rename("./current/next.so","./current/libphysics.so.1"))
end
replace("./legacy/libphysics.so.1")
local before=ns.new()
local original=before:load("./current/game.so")
assert(original.simulate(100)==101)
replace("./modern/libphysics.so.1")
local after=ns.new()
local nextGame=after:load("./current/game.so")
assert(original.simulate(100)==101 and nextGame.simulate(100)==200)
before:close()
after:close()
replace("./legacy/libphysics.so.1")
print("namespace hot replacement PASS")

local earth=ns.lua()
local mars=ns.lua("./modern/libphysics.so.1",true)
earth:execute("counter=42")
mars:execute("counter=9001")
assert(earth:eval("counter")==42 and mars:eval("counter")==9001)
for _,vm in ipairs{earth,mars} do
    vm:execute([[
        package.cpath='./nested/?.so'
        native=require("native")
        value,calls,tls=native(100)
        assert(calls==1 and tls==1)
    ]])
end
assert(earth:eval("value")==101 and mars:eval("value")==200)
assert(not pcall(earth.execute,earth,"error('nested error')"))
assert(earth:eval("'still alive'")=="still alive")
earth:close()
assert(not pcall(earth.eval,earth,"1"))
mars:execute("value,calls,tls=native(100); assert(calls==2 and tls==2)")
mars:close()
print("nested Lua runtimes PASS")
