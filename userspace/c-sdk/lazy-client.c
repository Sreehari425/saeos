/* The provider is introduced after this object has already been loaded. */
extern int tick(void);
int use_tick(void) { return tick(); }
#ifdef BROKEN
extern void absent_plt(void);
void fail(void) { absent_plt(); }
#endif
