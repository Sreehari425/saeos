.PHONY: all first second
all: first second
first:
	/test/port-test barrier first.ready second.ready
second:
	/test/port-test barrier second.ready first.ready
