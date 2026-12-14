/*
 * SaeOS Argon2id shadow authentication backend for OpenDoas.
 * Replaces upstream shadow.c (which expects glibc getspnam/crypt) by calling
 * libsaeos's audited saeos_verify_shadow() helper in libc.so.1.
 */

#include "config.h"

#include <err.h>
#include <errno.h>
#include <limits.h>
#include <stdio.h>
#include <string.h>
#include <syslog.h>
#include <unistd.h>

#ifdef HAVE_READPASSPHRASE
#include <readpassphrase.h>
#else
#include "sys-readpassphrase.h"
#endif

#include "openbsd.h"
#include "doas.h"

#ifndef HOST_NAME_MAX
#define HOST_NAME_MAX 64
#endif

void
shadowauth(const char *myname, int persist)
{
	char *challenge, *response, rbuf[1024], cbuf[128];
	char host[HOST_NAME_MAX + 1];

	(void)persist;

	if (gethostname(host, sizeof(host)) != 0)
		snprintf(host, sizeof(host), "?");
	snprintf(cbuf, sizeof(cbuf),
	    "\rdoas (%.32s@%.32s) password: ", myname, host);
	challenge = cbuf;

	response = readpassphrase(challenge, rbuf, sizeof(rbuf), RPP_REQUIRE_TTY);
	if (response == NULL && errno == ENOTTY) {
		syslog(LOG_AUTHPRIV | LOG_NOTICE,
		    "tty required for %s", myname);
		errx(1, "a tty is required");
	}
	if (response == NULL)
		err(1, "readpassphrase");

	int ok = (saeos_verify_shadow(myname, response) == 0);
	explicit_bzero(rbuf, sizeof(rbuf));
	if (!ok) {
		syslog(LOG_AUTHPRIV | LOG_NOTICE, "failed auth for %s", myname);
		errx(1, "Authentication failed");
	}
}
