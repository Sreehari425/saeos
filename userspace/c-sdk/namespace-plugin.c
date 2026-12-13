#include <link.h>
#include <errno.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <pthread.h>
#include <string.h>
#ifdef OVERSIZE
__attribute__((tls_model("initial-exec"))) _Thread_local char huge[300000];
char *big(void){return huge;}
#elif defined(AUDITOR)
unsigned la_version(unsigned n){return n;}
unsigned la_objopen(struct link_map *m,Lmid_t id,uintptr_t *cookie){
    *cookie=id;
    return LA_FLG_BINDTO|LA_FLG_BINDFROM;
}
static int alt(void){return 9001;}
uintptr_t la_symbind64(Elf64_Sym *s,unsigned i,uintptr_t *a,uintptr_t *b,unsigned *flags,const char *name){
    if(*b && !strcmp(name,"marker"))return (uintptr_t)alt;
    return s->st_value;
}
#else
static int global;
static _Thread_local int local=40;
__attribute__((tls_model("initial-exec"))) static _Thread_local int fixed=10;
static _Thread_local int zero;
__attribute__((constructor)) static void init(void){global++;}
int bump(void){return global++;}
int marker(void){return 1;}
int probe(void){
    void *p=malloc(4096);
    if(!p)return -1;
    memset(p,10,4096);
    free(p);
    errno=73;
    return ++local + ++fixed + zero++;
}
int *error_slot(void){return &errno;}
static void *run(void *arg){
    return (void*)(uintptr_t)probe();
}
int spawn(pthread_t *t){return pthread_create(t,NULL,run,NULL);}
static int *exited;
static void at_exit(void){*exited=1;}
static void destroy(void *arg){*(int*)arg=77;}
extern int __cxa_thread_atexit(void (*)(void*),void*,void*);
static void *waiting(void *arg){
    atomic_int *signal=arg;
    if(__cxa_thread_atexit(destroy,signal+1,NULL))return NULL;
    atomic_store(signal,1);
    while(atomic_load(signal)==1){}
    pthread_exit((void*)123);
}
int hold(pthread_t *thread,atomic_int *state,int *exit_flag){
    exited=exit_flag;
    if(atexit(at_exit))return -1;
    return pthread_create(thread,NULL,waiting,state);
}
int nested(void){
    void *h=dlopen("/test/libversions.so",RTLD_NOW|RTLD_GLOBAL);
    if(!h)return -1;
    int (*f)(void)=dlvsym(RTLD_DEFAULT,"number","TEST_1");
    int result=f?f():-1;
    dlclose(h);
    return result;
}
#endif
