// Guest benchmark. Keep diagnostic output and procfs reads outside timed spans.
#include <link.h>
#include <time.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include <pthread.h>
#include <fcntl.h>
#include <unistd.h>

#define CHECK(x) do{if(!(x)){fprintf(stderr,"namespace benchmark failed %d %s\n",__LINE__,dlerror());exit(13);}}while(0)
typedef unsigned long long ns;
typedef int (*simulate_fn)(int);
static ns now(void){
    struct timespec t;
    CHECK(!clock_gettime(CLOCK_MONOTONIC,&t));
    return t.tv_sec*1000000000ULL+t.tv_nsec;
}
static int compare(const void *x,const void *y){
    ns a=*(const ns*)x,b=*(const ns*)y;
    return (a>b)-(a<b);
}
extern size_t __saeos_loader_allocations(void);
static int enumerate(Lmid_t id,struct link_map *m,void *arg){
    while(m){++*(int*)arg;m=m->l_next;}
    return 0;
}
static simulate_fn tls_call;
static ns worker_ns;
static void *worker(void *p){
    ns t=now();
    int value=tls_call(100);
    worker_ns=now()-t;
    CHECK(value==101);
    return NULL;
}
enum metric {CREATE,FOREIGN,LOCAL,FIRST,REPEAT,WALK,TLS,NEW_TLS,DESTROY,VM_START,VM_RUN,NMETRICS};
static const char *names[]={"create","foreign","local","first","repeat","iterate","tls","thread_tls","destroy","lua_start","lua_run"};
static ns samples[NMETRICS][30];
static const char *mode;
static int diagnose;
static void run(int count,int flags){
    const char *path="./legacy/game.so";
    void *siblings[16];
    for(int i=1;i<count;i++){
        siblings[i]=dlmopen(-1,path,flags|RTLD_GLOBAL);
        CHECK(siblings[i]);
        CHECK(((simulate_fn)dlsym(siblings[i],"simulate"))(100)==101);
    }
    ns cold=0;
    size_t baseline=0;
    for(int r=-5;r<(diagnose?-4:30);r++){
        ns row[NMETRICS]={0};
        ns t=now();
        void *h=count?dlmopen(-1,path,flags|RTLD_GLOBAL):dlopen(path,flags|RTLD_GLOBAL);
        row[CREATE]=now()-t;
        if(r==-5)cold=row[CREATE];
        CHECK(h);
        Lmid_t id;
        CHECK(!dlinfo(h,RTLD_DI_LMID,&id));
        t=now();
        simulate_fn fn=dlsym(h,"simulate");
        row[FOREIGN]=now()-t;
        CHECK(fn);
        t=now();
        CHECK(fn(100)==101);
        row[FIRST]=now()-t;
        t=now();
        for(int i=0;i<100;i++)CHECK(fn(100)==101);
        row[REPEAT]=(now()-t)/100;
        void *(*lookup)(void)=dlsym(h,"local_lookup");
        CHECK(lookup);
        t=now();
        CHECK(lookup());
        row[LOCAL]=now()-t;
        int maps=0;
        t=now();
        CHECK(!dl_iterate_namespaces(enumerate,&maps));
        row[WALK]=now()-t;
        if(r==0||diagnose){
            char data[160]={0};
            int fd=open("/proc/dynamic-stats",O_RDONLY);
            CHECK(fd>=0&&read(fd,data,sizeof data-1)>0&&!close(fd));
            unsigned regions,shared,free,cached,aliases;
            CHECK(sscanf(data,"%u %u %u %u %u",&regions,&shared,&free,&cached,&aliases)==5);
            printf("ns-memory %s %d maps=%d allocations=%zu regions=%u shared=%u free=%u cache=%u aliases=%u\n",mode,count,maps,__saeos_loader_allocations(),regions,shared,free,cached,aliases);
        }
        void *physics=dlmopen(id,"./libphysics.so",flags);
        CHECK(physics);
        tls_call=dlsym(physics,"simulate");CHECK(tls_call);
        t=now();
        CHECK(tls_call(100)==101);
        row[TLS]=now()-t;
        pthread_t th;
        CHECK(!pthread_create(&th,NULL,worker,NULL)&&!pthread_join(th,NULL));
        row[NEW_TLS]=worker_ns;
        CHECK(!dlclose(physics));
        void *bridge=dlmopen(id,"./nested/runtime.so",flags);
        CHECK(bridge);
        int (*start)(void)=dlsym(bridge,"bridge_start");
        int (*exec)(const char*,int,char*,size_t,long long*)=dlsym(bridge,"bridge_run");
        void (*stop)(void)=dlsym(bridge,"bridge_stop");
        CHECK(start&&exec&&stop);
        t=now();CHECK(!start());row[VM_START]=now()-t;
        long long out;
        char buf[256];
        t=now();CHECK(exec("return 6*7",1,buf,sizeof buf,&out)==1&&out==42);row[VM_RUN]=now()-t;
        stop();CHECK(!dlclose(bridge));
        t=now();CHECK(!dlclose(h));row[DESTROY]=now()-t;
        if(r==-1)baseline=__saeos_loader_allocations();
        if(r>=0){
            CHECK(baseline==__saeos_loader_allocations());
            for(int i=0;i<NMETRICS;i++)samples[i][r]=row[i];
        }
    }
    if(!diagnose)for(int i=0;i<NMETRICS;i++){
        ns *s=samples[i];qsort(s,30,sizeof *s,compare);
        printf("ns-time %s %d %s median_ns=%llu p95_ns=%llu cold_create_ns=%llu\n",mode,count,names[i],(s[14]+s[15])/2,s[28],cold);
    }
    for(int i=1;i<count;i++)CHECK(!dlclose(siblings[i]));
}
int main(int argc,char **argv){
    CHECK(argc==2);mode=argv[1];
    diagnose=!strcmp(mode,"diagnostics");
    int flags=!strcmp(mode,"eager")?RTLD_NOW:RTLD_LAZY;
    run(0,flags);
    for(int n=1;n<=16;n*=2)run(n,flags);
    puts("namespace bench PASS");
    return 0;
}
