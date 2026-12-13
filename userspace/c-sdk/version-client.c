extern int number(void), legacy(void);
extern int datum;
extern _Thread_local int counter;
__asm__(".symver legacy,number@TEST_1");
int check_versions(void)
{
    return legacy() == 1 && number() == 2 && datum == 42 && counter++ == 22;
}
#ifdef EXEC
int main(void) { return !check_versions(); }
#endif
