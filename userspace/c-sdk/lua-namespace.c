/* Build this source separately for each side of the Lua ABI boundary. */
#include <lua.h>
#include <lauxlib.h>
#include <lualib.h>
#include <link.h>
#include <string.h>
#include <stdio.h>
#ifdef NATIVE
extern int simulate(int);
static int instances;
static _Thread_local int calls;
static int run(lua_State *L){
    lua_pushinteger(L,simulate(luaL_checkinteger(L,1)));
    lua_pushinteger(L,++instances);
    lua_pushinteger(L,++calls);
    return 3;
}
int luaopen_native(lua_State *L){
    lua_pushcfunction(L,run);
    return 1;
}
#elif defined(BRIDGE)
// Each copy owns one interpreter. No Lua objects cross the boundary.
static lua_State *vm;
static int libraries(lua_State *L){luaL_openlibs(L);return 0;}
int bridge_start(void){
    vm=luaL_newstate();
    if(!vm)return -1;
    lua_pushcfunction(vm,libraries);
    return lua_pcall(vm,0,0,0);
}
void bridge_stop(void){if(vm)lua_close(vm);vm=NULL;}
int bridge_run(const char *code,int eval,char *out,size_t cap,long long *number){
    lua_settop(vm,0);
    if(luaL_loadstring(vm,code)||lua_pcall(vm,0,eval,0)){
        const char *s=lua_type(vm,-1)==LUA_TSTRING?lua_tostring(vm,-1):"nested Lua error";
        snprintf(out,cap,"%s",s);
        return -1;
    }
    if(!eval)return 0;
    if(lua_isinteger(vm,-1)){*number=lua_tointeger(vm,-1);return 1;}
    if(lua_type(vm,-1)==LUA_TSTRING){
        size_t n;
        const char *s=lua_tolstring(vm,-1,&n);
        if(n<cap){memcpy(out,s,n);out[n]=0;return (int)n+2;}
    }
    snprintf(out,cap,"expected integer or short string");
    return -1;
}
#else
#define META "saeos.namespace"
struct world {
    Lmid_t id;
    int count,closed,flags;
    void *handles[32];
    void (*stop)(void);
    int (*run)(const char*,int,char*,size_t,long long*);
};
static struct world *world(lua_State *L,int index){
    struct world *w=luaL_checkudata(L,index,META);
    if(w->closed)luaL_error(L,"namespace closed");
    return w;
}
static int close_world(lua_State *L){
    struct world *w=luaL_checkudata(L,1,META);
    if(w->closed)return 0;
    w->closed=1;
    if(w->stop)w->stop();
    while(w->count)dlclose(w->handles[--w->count]);
    return 0;
}
static void *load(lua_State *L,struct world *w,const char *path){
    if(w->count==32)luaL_error(L,"handle limit");
    void *h=dlmopen(w->id,path,w->flags|RTLD_GLOBAL);
    if(!h)luaL_error(L,"%s",dlerror());
    w->handles[w->count++]=h;
    if(dlinfo(h,RTLD_DI_LMID,&w->id))luaL_error(L,"%s",dlerror());
    return h;
}
static int simulate(lua_State *L){
    struct world *w=world(L,lua_upvalueindex(1));
    int index=lua_tointeger(L,lua_upvalueindex(2));
    int (*f)(int)=dlsym(w->handles[index],"simulate");
    if(!f)return luaL_error(L,"%s",dlerror());
    lua_pushinteger(L,f(luaL_checkinteger(L,1)));
    return 1;
}
static int plugin(lua_State *L){
    struct world *w=world(L,1);
    load(L,w,luaL_checkstring(L,2));
    lua_newtable(L);
    lua_pushvalue(L,1);
    lua_pushinteger(L,w->count-1);
    lua_pushcclosure(L,simulate,2);
    lua_setfield(L,-2,"simulate");
    return 1;
}
static int id(lua_State *L){lua_pushinteger(L,world(L,1)->id);return 1;}
static int execute(lua_State *L){
    struct world *w=world(L,1);
    if(!w->run)return luaL_error(L,"no interpreter");
    int eval=lua_toboolean(L,lua_upvalueindex(1));
    const char *s=luaL_checkstring(L,2);
    if(eval)s=lua_pushfstring(L,"return %s",s);
    char buf[2048];long long n=0;
    int r=w->run(s,eval,buf,sizeof buf,&n);
    if(r<0)return luaL_error(L,"%s",buf);
    if(!r)return 0;
    if(r==1)lua_pushinteger(L,n);
    else lua_pushlstring(L,buf,r-2);
    return 1;
}
static int create(lua_State *L){
    int nested=lua_toboolean(L,lua_upvalueindex(1));
    const char *provider=nested?luaL_optstring(L,1,"./legacy/libphysics.so.1"):NULL;
    int flags=lua_toboolean(L,nested?2:1)?RTLD_LAZY:RTLD_NOW;
    struct world *w=lua_newuserdatauv(L,sizeof *w,0);
    memset(w,0,sizeof *w); w->id=LM_ID_NEWLM; w->flags=flags;
    luaL_setmetatable(L,META);
    if(nested){
        load(L,w,provider);
        void *h=load(L,w,"./nested/runtime.so");
        int (*start)(void)=dlsym(h,"bridge_start");
        w->stop=dlsym(h,"bridge_stop");
        w->run=dlsym(h,"bridge_run");
        if(!start||!w->stop||!w->run||start())return luaL_error(L,"cannot start nested Lua");
    }
    return 1;
}
int luaopen_namespace(lua_State *L){
    luaL_newmetatable(L,META);
    lua_pushvalue(L,-1);lua_setfield(L,-2,"__index");
    const luaL_Reg methods[]={{"load",plugin},{"id",id},{"close",close_world},{"__gc",close_world},{NULL,NULL}};
    luaL_setfuncs(L,methods,0);
    for(int i=0;i<2;i++){
        lua_pushboolean(L,i);lua_pushcclosure(L,execute,1);lua_setfield(L,-2,i?"eval":"execute");
    }
    lua_newtable(L);
    for(int i=0;i<2;i++){
        lua_pushboolean(L,i);lua_pushcclosure(L,create,1);lua_setfield(L,-2,i?"lua":"new");
    }
    return 1;
}
#endif
