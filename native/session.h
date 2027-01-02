/* One RDP session over libfreerdp. Adapted from the Android app's
 * native/session.c; see DESIGN.md. */
#pragma once

#include <stddef.h>
#include <stdint.h>

/* What's on a clipboard. */
typedef enum
{
	PR_CLIP_TEXT, /* UTF-16 without a terminator; may be unaligned */
	PR_CLIP_PNG,
	PR_CLIP_DIB, /* a Windows bitmap without its file header */
	/* Files. For paste, their file:// URLs, each ended by CR LF. For copied, only
	 * that there are some: see pr_take_files. */
	PR_CLIP_FILES
} PrClip;

typedef struct
{
	void* user;
	/* The framebuffer (BGRX) changed inside (x, y, w, h). Any thread. */
	void (*frame)(void* user, const uint8_t* data, uint32_t width, uint32_t height,
	              uint32_t stride, int32_t x, int32_t y, int32_t w, int32_t h);
	/* Returns 1 to accept and remember, 2 to accept this once, 0 to refuse. */
	uint32_t (*verify_cert)(void* user, const char* host, uint16_t port, const char* common_name,
	                        const char* issuer, const char* fingerprint, int changed,
	                        const char* old_fingerprint, uint32_t flags);
	/* Fills the out buffers and returns 1, or returns 0 to cancel. */
	int (*authenticate)(void* user, const char* username, const char* domain, char* user_out,
	                    size_t user_len, char* pass_out, size_t pass_len, char* domain_out,
	                    size_t domain_len);
	/* Also after each reconnect. */
	void (*connected)(void* user);
	/* The connection dropped (first), or connecting again failed. Blocks until
	 * it's time to try, and returns 1; or returns 0 to give up. */
	int (*retry)(void* user, int first);
	/* The mouse pointer has a new shape: BGRA pixels, not premultiplied, and
	 * the spot in them that points. NULL is the usual arrow, and a width of 0
	 * hides it. Any thread. */
	void (*pointer)(void* user, const uint8_t* pixels, uint32_t width, uint32_t height, uint32_t x,
	                uint32_t y);
	/* Something was copied on the computer. Any thread. */
	void (*copied)(void* user, PrClip kind, const void* data, size_t size);
	/* The computer pastes what pr_offer_clip offered. Returns its bytes to
	 * free(), or NULL. Any thread. */
	void* (*paste)(void* user, PrClip kind, size_t* size);
	/* pr_take_files is done, and whether it worked. Any thread. */
	void (*took_files)(void* user, int ok);
} PrCallbacks;

typedef struct PrContext PrContext;

/* A display that the desktop is on, in pixels. The primary one is at 0, 0, so
 * others can be at negative places. scale is in percent. */
typedef struct
{
	int32_t x, y;
	uint32_t width, height, scale;
	int32_t primary;
} PrDisplay;

#define PR_MAX_DISPLAYS 16

/* Parses FreeRDP command-line style arguments (argv[0] is ignored). video is
 * whether to offer H.264. Returns NULL if they're invalid. */
PrContext* pr_new(int argc, char** argv, int video, const PrCallbacks* cb);
/* Not while pr_run is running. */
void pr_free(PrContext* pc);

/* Starts with a desktop on several displays, for servers that can't change it
 * later. Before pr_run. */
int pr_start_on(PrContext* pc, const PrDisplay* displays, size_t count);

/* Connects and runs until the session ends. Returns FreeRDP's last error
 * code (0 for a normal end); see pr_error_info for the server's reason. */
uint32_t pr_run(PrContext* pc);
uint32_t pr_error_info(PrContext* pc);
const char* pr_error_name(uint32_t code);
const char* pr_error_info_name(uint32_t code);

/* These may be called from any thread until pr_free. */
void pr_stop(PrContext* pc);
/* Asks the server to lay the desktop out on these displays. A server that can't
 * have as many gets only the primary one. */
void pr_lay_out(PrContext* pc, const PrDisplay* displays, size_t count);

/* The app's clipboard changed: what it holds now. */
void pr_offer_clip(PrContext* pc, int has_text, int has_picture, int has_files);
/* Puts the files that were copied on the computer on the Mac's clipboard. Each
 * is fetched when somebody pastes it. The main thread has to run the main
 * dispatch queue. */
void pr_take_files(PrContext* pc);

/* Input is queued, and sent in order. */
/* key is a Mac virtual key code (NSEvent.keyCode), which names a position on
 * the keyboard. Codes without a counterpart, such as fn, are ignored. */
void pr_key(PrContext* pc, int down, int repeat, uint32_t key);
/* Types text, or presses its keys while Ctrl, Alt or Win is held. */
void pr_text(PrContext* pc, const uint16_t* utf16, size_t len);
/* Whether pr_text can type all of it. Only once connected. */
int pr_can_type(PrContext* pc, const uint16_t* utf16, size_t len);
/* flags are RDP's PTR_FLAGS_* and PTR_XFLAGS_*. */
void pr_mouse(PrContext* pc, uint16_t flags, uint16_t x, uint16_t y);
void pr_mouse_ext(PrContext* pc, uint16_t flags, uint16_t x, uint16_t y);
/* Which locks are on: RDP's KBD_SYNC_*. */
void pr_locks(PrContext* pc, uint32_t flags);
