int data1 = 17, data2 = 42;
_Thread_local int tls1 = 11, tls2 = 22;
int one(void) { return 1; }
int two(void) { return 2; }
__asm__(".symver one,number@TEST_1");
__asm__(".symver two,number@@TEST_2");
__asm__(".symver data1,datum@TEST_1");
__asm__(".symver data2,datum@@TEST_2");
__asm__(".symver tls1,counter@TEST_1");
__asm__(".symver tls2,counter@@TEST_2");

__attribute__((section(".parent"), used, retain,
               aligned(4))) static const unsigned char parent_record[8] = {0};
