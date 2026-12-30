/* Checks that FreeRDP was built and linked properly, without a server. Built
 * and run by test.sh. */
#include "session.h"

#include <stdio.h>
#include <string.h>

#include <freerdp/freerdp.h>
#include <winpr/input.h>

static int failures;

static void check(int ok, const char* what)
{
	printf("%s: %s\n", ok ? "ok" : "FAILED", what);
	failures += !ok;
}

static DWORD scancode(DWORD mac_key)
{
	return GetVirtualScanCodeFromVirtualKeyCode(
	    GetVirtualKeyCodeFromKeycode(mac_key, WINPR_KEYCODE_TYPE_APPLE), 4);
}

int main(void)
{
	/* So that a crash doesn't lose what came before it. */
	(void)setvbuf(stdout, NULL, _IOLBF, 0);
	const PrCallbacks cb = { 0 };
	printf("FreeRDP %s\n", freerdp_get_version_string());
	check(strstr(freerdp_get_build_config(), "WITH_APPLE_VIDEOTOOLBOX=ON") != NULL,
	      "has the Mac's video decoder");
	check(strstr(freerdp_get_build_config(), "WITH_MACAUDIO=ON") != NULL, "has the Mac's sound");

	check(scancode(0x08) == 0x2E, "C is C");
	check(scancode(0x3B) == 0x1D, "Control is left Ctrl");
	check(scancode(0x3D) == 0x138, "right Option is AltGr");
	check(scancode(0x7B) == 0x14B, "the left arrow is an extended key");

	char* bad[] = { "plainrdp", "/no-such-option" };
	check(pr_new(2, bad, 1, &cb) == NULL, "refuses bad arguments");

	/* Nothing listens on port 1. FreeRDP blanks the password where it stands, so
	 * it can't be a literal. */
	char password[] = "/p:test";
	char* args[] = { "plainrdp", "/v:127.0.0.1:1", "/u:test", password, "/gfx", "/sound",
		             "+clipboard", "/dynamic-resolution" };
	PrContext* pc = pr_new(sizeof(args) / sizeof(args[0]), args, 1, &cb);
	check(pc != NULL, "takes good arguments");
	if (pc)
	{
		const char* error = pr_error_name(pr_run(pc));
		printf("    %s\n", error);
		check(strcmp(error, "ERRCONNECT_CONNECT_FAILED") == 0, "says that it can't connect");
		pr_free(pc);
	}
	return failures != 0;
}
