#include <link.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdatomic.h>
#include <errno.h>
#include <unistd.h>
#include <fcntl.h>
#define CHECK(x) do{if(!(x)){printf("namespace failed line %d %s %s\n",__LINE__,#x,dlerror());exit(2);}}while(0)
typedef int (*Fn)(void);
static Fn a,b;
static atomic_int ready;
static void *worker(void *p){
    while(!atomic_load(&ready)){}
    CHECK(a()==52 && b()==52 && a()==55);
    return NULL;
}
static void *race(void *unused){
    for(int i=0;i<10;i++){
        void *h=dlmopen(-1,"/test/ns.so",RTLD_LAZY);
        CHECK(h&&((Fn)dlsym(h,"probe"))()==52&&!dlclose(h));
    }
    return NULL;
}
static int count(Lmid_t id,struct link_map *head,void *p){
    CHECK(head && !head->l_prev);
    ++*(int*)p;
    return 0;
}
static int number(void){int n=0;CHECK(!dl_iterate_namespaces(count,&n));return n;}
extern size_t __saeos_loader_allocations(void);
static unsigned stats(unsigned *regions){
    char data[160]={0};
    int fd=open("/proc/dynamic-stats",O_RDONLY);
    CHECK(fd>=0&&read(fd,data,sizeof data-1)>0&&!close(fd));
    unsigned shared,free,cached,aliases;
    CHECK(sscanf(data,"%u %u %u %u %u",regions,&shared,&free,&cached,&aliases)==5);
    return aliases;
}
__attribute__((noinline)) void ns_debug_start(void){__asm__ volatile("nop");}
__attribute__((noinline)) void ns_debug_end(void){__asm__ volatile("nop");}
int main(int argc,char **argv){
    void *h[16];
    Lmid_t x,y;
    pthread_t t,u;
    CHECK(number()==1);
    CHECK(!dlmopen(LM_ID_NEWLM,NULL,RTLD_NOW)&&dlerror());
    CHECK(!dlmopen(-4,"/test/ns.so",RTLD_NOW)&&dlerror());
    CHECK(!dlmopen(-1,"/lib/broken.so",RTLD_NOW)&&dlerror());
    CHECK(!dlmopen(-1,"/test/big.so",RTLD_NOW)&&dlerror());
    CHECK(number()==1);
    CHECK(!pthread_create(&t,NULL,worker,NULL));
    ns_debug_start();
    h[0]=dlmopen(-1,"/test/ns.so",RTLD_LAZY);
    CHECK(h[0]);
    a=dlsym(h[0],"probe"); CHECK(a&&a()==52);
    unsigned regions,shared=stats(&regions);
    h[1]=dlmopen(-1,"/test/ns.so",RTLD_NOW|RTLD_GLOBAL);
    CHECK(h[1]&&h[0]!=h[1]);
    b=dlsym(h[1],"probe");
    CHECK(b&&b!=a&&b()==52&&a()==55);
    CHECK(stats(&regions)>shared);
    CHECK(!dlinfo(h[0],RTLD_DI_LMID,&x)&&!dlinfo(h[1],RTLD_DI_LMID,&y)&&x!=y&&x&&y);
    CHECK(number()==3);
    CHECK(!dlsym(RTLD_DEFAULT,"probe")&&dlerror());
    CHECK(((Fn)dlsym(h[0],"marker"))()==(getenv("AUDITED")?9001:1));
    Fn i=dlsym(h[0],"bump"),j=dlsym(h[1],"bump");
    CHECK(i()==1&&i()==2&&j()==1);
    int *(*e)(void)=dlsym(h[0],"error_slot");
    CHECK(e()!=&errno&&*e()==73);
    Dl_info info;CHECK(dladdr(a,&info)&&!strcmp(info.dli_sname,"probe"));
    void *again=dlmopen(x,"/test/ns.so",RTLD_NOW);
    CHECK(again==h[0]&&!dlclose(again));
    atomic_store(&ready,1);
    CHECK(!pthread_join(t,NULL));
    int (*spawn)(pthread_t*)=dlsym(h[1],"spawn");
    CHECK(spawn&&!spawn(&u));
    void *v;CHECK(!pthread_join(u,&v)&&(uintptr_t)v==52);
    CHECK(!dlclose(h[0])&&!dlclose(h[1]));
    ns_debug_end();
    CHECK(number()==1&&!dladdr(a,&info));
    CHECK(!dlmopen(x,"/test/ns.so",RTLD_NOW)&&dlerror());
    CHECK(!dlsym(h[0],"probe")&&dlerror());
    for(int k=0;k<16;k++){h[k]=dlmopen(-1,"/test/ns.so",RTLD_LAZY);CHECK(h[k]);}
    CHECK(number()==17&&!dlmopen(-1,"/test/ns.so",RTLD_NOW)&&dlerror());
    CHECK(((Fn)dlsym(h[0],"nested"))()==1);
    for(int k=0;k<16;k++) CHECK(!dlclose(h[k]));
    CHECK(number()==1);
    void *pin=dlmopen(-1,"/test/ns.so",RTLD_NOW);
    CHECK(pin);
    int (*hold)(pthread_t*,atomic_int*,int*)=dlsym(pin,"hold");
    atomic_int signal[2]={0,0};
    int exited=0;
    CHECK(hold&&!hold(&u,signal,&exited));
    while(!atomic_load(signal)){}
    CHECK(!dlclose(pin)&&number()==2&&!exited);
    atomic_store(signal,2);
    CHECK(!pthread_join(u,&v)&&(uintptr_t)v==123&&signal[1]==77&&exited&&number()==1);
    CHECK(!pthread_create(&t,NULL,race,NULL)&&!pthread_create(&u,NULL,race,NULL));
    CHECK(!pthread_join(t,NULL)&&!pthread_join(u,NULL)&&number()==1);
    int loops=argc>1&&!strcmp(argv[1],"stress")?10000:20;
    size_t warm=0;unsigned r=0;
    for(int k=0;k<loops;k++){
        void *p=dlmopen(-1,"/test/ns.so",RTLD_LAZY);
        CHECK(p&&((Fn)dlsym(p,"probe"))()==52&&!dlclose(p));
        if(k==10){stats(&r);warm=__saeos_loader_allocations();}
        if(k>10&&k%100==99){stats(&regions);CHECK(r==regions&&warm==__saeos_loader_allocations());}
    }
    printf("namespace isolation PASS cycles=%d\n",loops);
    return 0;
}
