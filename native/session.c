/*
 * The FreeRDP side of a session: connects, runs the event loop, renders with
 * FreeRDP's GDI into a BGRX framebuffer, and reports frames and prompts
 * through PrCallbacks.
 */

#include "session.h"

#include <math.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <freerdp/freerdp.h>
#include <freerdp/channels/channels.h>
#include <freerdp/channels/cliprdr.h>
#include <freerdp/channels/disp.h>
#include <freerdp/channels/rdpgfx.h>
#include <freerdp/client.h>
#include <freerdp/client/channels.h>
#include <freerdp/client/client_cliprdr_file.h>
#include <freerdp/client/cliprdr.h>
#include <freerdp/client/cmdline.h>
#include <freerdp/client/disp.h>
#include <freerdp/client/rdpgfx.h>
#include <freerdp/codec/color.h>
#include <freerdp/error.h>
#include <freerdp/event.h>
#include <freerdp/gdi/gdi.h>
#include <freerdp/graphics.h>
#include <freerdp/utils/cliprdr_utils.h>

#include <winpr/clipboard.h>
#include <winpr/crt.h>
#include <winpr/input.h>
#include <winpr/string.h>
#include <winpr/synch.h>
#include <winpr/user.h>
#include <winpr/sysinfo.h>

/* The app keeps what a session's process writes here as its log. */
#define LOG(...) ((void)fprintf(stderr, "plainrdp: " __VA_ARGS__), (void)fputc('\n', stderr))

/* The fn key. WinPR would make it the right Windows key. */
#define PR_MAC_KEY_FN 0x3F

typedef enum
{
	PR_INPUT_KEY,
	PR_INPUT_CHAR,
	PR_INPUT_MOUSE,
	PR_INPUT_MOUSE_EXT,
	PR_INPUT_LOCKS
} PrInputType;

typedef struct
{
	PrInputType type;
	BOOL down, repeat;
	/* The key code, character, or flags. */
	UINT32 value;
	UINT16 x, y;
} PrInput;

struct PrContext
{
	rdpClientContext common;
	PrCallbacks cb;
	HANDLE wake;
	atomic_bool stop;

	DispClientContext* disp;
	/* Set on the channel's thread, read on the session loop's. */
	atomic_bool disp_ready;
	atomic_bool disp_caps_new;
	UINT32 disp_max_monitors, disp_area_a, disp_area_b;
	/* The layout the app wants; written on any thread, so hold resize_lock. */
	CRITICAL_SECTION resize_lock;
	BOOL resize_lock_ready;
	BOOL resize_pending;
	PrDisplay displays[PR_MAX_DISPLAYS];
	size_t display_count;
	UINT64 layout_sent_ms; /* session loop's thread only */

	CliprdrClientContext* clip; /* session loop's thread only */
	/* Set on any thread, read on the session loop's. */
	atomic_bool clip_ready, clip_has_text, clip_has_picture, clip_has_files, clip_offer;
	atomic_bool clip_take;
	/* FreeRDP's part of copying files. */
	CliprdrFileContext* files;
	/* The list of files copied on the computer, as it came. Hold files_lock. */
	CRITICAL_SECTION files_lock;
	BOOL files_lock_ready;
	BYTE* file_list;
	size_t file_list_size;
	/* What to fetch of the computer's latest copy; a format of 0 is nothing.
	 * The clipboard channel's thread only. */
	UINT32 fetch_format;
	PrClip fetch_kind;
	BOOL fetch_waiting, fetch_stale;

	/* What the user did, in order; written on any thread, so hold input_lock. */
	CRITICAL_SECTION input_lock;
	BOOL input_lock_ready;
	PrInput* input;
	size_t input_len, input_size;
	/* Modifiers held down in the session. Session loop's thread only. */
	UINT32 held;

	/* FreeRDP's own handler, which ours calls. */
	pcRdpgfxDecodeResult decode_result;
	/* The H.264 decoder failed. Set on the channel's thread. */
	atomic_bool video_failed;
	/* Session loop's thread only. */
	BOOL video, video_failed_before;
	/* The sign-in, for connecting again. */
	char *username, *password, *domain;
	BOOL reconnecting;
	UINT64 connected_ms;
};

/* This Mac's H.264 decoder doesn't work with RDP. */
static atomic_bool g_no_video;

static PrContext* pr_ctx(rdpContext* context)
{
	return (PrContext*)context;
}

/* ------------------------------------------------------------------------ */
/* Painting */

static BOOL pr_begin_paint(rdpContext* context)
{
	rdpGdi* gdi = context->gdi;
	if (gdi && gdi->primary && gdi->primary->hdc && gdi->primary->hdc->hwnd)
		gdi->primary->hdc->hwnd->invalid->null = TRUE;
	return TRUE;
}

static void pr_send_frame(PrContext* pc, INT32 x, INT32 y, INT32 w, INT32 h)
{
	rdpGdi* gdi = pc->common.context.gdi;
	if (!gdi || !gdi->primary_buffer)
		return;
	pc->cb.frame(pc->cb.user, gdi->primary_buffer, (uint32_t)gdi->width, (uint32_t)gdi->height,
	             gdi->stride, x, y, w, h);
}

static BOOL pr_end_paint(rdpContext* context)
{
	rdpGdi* gdi = context->gdi;
	if (!gdi || !gdi->primary || !gdi->primary->hdc || !gdi->primary->hdc->hwnd)
		return TRUE;
	HGDI_WND hwnd = gdi->primary->hdc->hwnd;
	if (hwnd->invalid->null)
		return TRUE;
	pr_send_frame(pr_ctx(context), hwnd->invalid->x, hwnd->invalid->y, hwnd->invalid->w,
	              hwnd->invalid->h);
	hwnd->invalid->null = TRUE;
	hwnd->ninvalid = 0;
	return TRUE;
}

static BOOL pr_desktop_resize(rdpContext* context)
{
	rdpSettings* settings = context->settings;
	UINT32 w = freerdp_settings_get_uint32(settings, FreeRDP_DesktopWidth);
	UINT32 h = freerdp_settings_get_uint32(settings, FreeRDP_DesktopHeight);
	if (!gdi_resize(context->gdi, w, h))
		return FALSE;
	pr_send_frame(pr_ctx(context), 0, 0, (INT32)w, (INT32)h);
	return TRUE;
}

/* ------------------------------------------------------------------------ */
/* Pointer. FreeRDP keeps the shapes that the server has sent, and frees them. */

typedef struct
{
	rdpPointer pointer;
	BYTE* pixels;
} PrPointer;

static BOOL pr_pointer_new(rdpContext* context, rdpPointer* pointer)
{
	PrPointer* shape = (PrPointer*)pointer;
	const UINT32 w = pointer->width, h = pointer->height;
	if (w == 0 || h == 0)
		return TRUE;
	shape->pixels = calloc((size_t)w * h, 4);
	if (!shape->pixels)
		return FALSE;
	if (!freerdp_image_copy_from_pointer_data(shape->pixels, PIXEL_FORMAT_BGRA32, w * 4, 0, 0, w, h,
	                                          pointer->xorMaskData, pointer->lengthXorMask,
	                                          pointer->andMaskData, pointer->lengthAndMask,
	                                          pointer->xorBpp, &context->gdi->palette))
	{
		/* The arrow will do; it isn't worth ending the session. */
		free(shape->pixels);
		shape->pixels = NULL;
	}
	return TRUE;
}

static void pr_pointer_free(rdpContext* context, rdpPointer* pointer)
{
	WINPR_UNUSED(context);
	PrPointer* shape = (PrPointer*)pointer;
	free(shape->pixels);
	shape->pixels = NULL;
}

static BOOL pr_pointer_set_null(rdpContext* context)
{
	static const BYTE none[4] = { 0 };
	PrContext* pc = pr_ctx(context);
	pc->cb.pointer(pc->cb.user, none, 0, 0, 0, 0);
	return TRUE;
}

static BOOL pr_pointer_set(rdpContext* context, rdpPointer* pointer)
{
	PrContext* pc = pr_ctx(context);
	if (pointer->width == 0 || pointer->height == 0)
		return pr_pointer_set_null(context);
	pc->cb.pointer(pc->cb.user, ((PrPointer*)pointer)->pixels, pointer->width, pointer->height,
	               pointer->xPos, pointer->yPos);
	return TRUE;
}

static BOOL pr_pointer_set_default(rdpContext* context)
{
	PrContext* pc = pr_ctx(context);
	pc->cb.pointer(pc->cb.user, NULL, 0, 0, 0, 0);
	return TRUE;
}

static BOOL pr_pointer_set_position(rdpContext* context, UINT32 x, UINT32 y)
{
	WINPR_UNUSED(context);
	WINPR_UNUSED(x);
	WINPR_UNUSED(y);
	return TRUE;
}

/* ------------------------------------------------------------------------ */
/* Display control (resizing the remote desktop to fit the screen) */

/* Servers drop a layout that comes too soon after the previous one (FreeRDP's
 * own clients wait 500 ms too). */
#define PR_LAYOUT_MIN_DELAY_MS 500

/* RDP knows only 100, 140 and 180. */
static UINT32 pr_device_scale(UINT32 scale)
{
	return scale > 100 ? 180 : 100;
}

/* Whether they can be sent: of sane sizes, and one primary at 0, 0. */
static BOOL pr_displays_ok(const PrDisplay* displays, size_t count)
{
	size_t primaries = 0;
	for (size_t i = 0; i < count && i < PR_MAX_DISPLAYS; i++)
	{
		const PrDisplay* d = &displays[i];
		if (d->width < 200 || d->height < 200 || d->width > 8192 || d->height > 8192 ||
		    abs(d->x) > 32767 || abs(d->y) > 32767 || (d->primary && (d->x != 0 || d->y != 0)))
			return FALSE;
		primaries += d->primary != 0;
	}
	return count <= PR_MAX_DISPLAYS && primaries == 1;
}

/* Sends the wanted layout if one is due. Runs only on the session loop's
 * thread. Returns how long to wait before calling again (INFINITE: nothing
 * is waiting). */
static DWORD pr_service_layout(PrContext* pc)
{
	EnterCriticalSection(&pc->resize_lock);
	if (atomic_exchange(&pc->disp_caps_new, false))
	{
		/* A new server instance: after a redirection (GNOME hands over from
		 * the login screen to the user's session) or a reconnect. It doesn't
		 * know the layout sent before, so send it again; and Windows ignores
		 * a layout sent right after the caps, so count them as a send. */
		LOG("display control ready (up to %u monitors, area %ux%u)", pc->disp_max_monitors,
		    pc->disp_area_a, pc->disp_area_b);
		pc->layout_sent_ms = GetTickCount64();
		if (pc->display_count)
			pc->resize_pending = TRUE;
	}
	const UINT64 now = GetTickCount64();
	const UINT64 due = pc->layout_sent_ms + PR_LAYOUT_MIN_DELAY_MS;
	const BOOL wanted = pc->disp && atomic_load(&pc->disp_ready) && pc->resize_pending;
	PrDisplay displays[PR_MAX_DISPLAYS];
	size_t count = pc->display_count;
	memcpy(displays, pc->displays, sizeof(displays));
	if (wanted && now >= due)
		pc->resize_pending = FALSE;
	LeaveCriticalSection(&pc->resize_lock);
	if (!wanted)
		return INFINITE;
	if (now < due)
		return (DWORD)(due - now);

	const UINT32 max_monitors = pc->disp_max_monitors ? pc->disp_max_monitors : 1;
	if (count > max_monitors)
	{
		LOG("the computer can't use %zu displays", count);
		for (size_t i = 0; i < count; i++)
			if (displays[i].primary)
				displays[0] = displays[i];
		count = 1;
	}
	/* Keep within the area the server says it supports, or it ignores us. Several
	 * displays would no longer fit together. */
	const UINT64 max_area = (UINT64)pc->disp_area_a * pc->disp_area_b * max_monitors;
	const UINT64 area = (UINT64)displays[0].width * displays[0].height;
	if (count == 1 && max_area && area > max_area)
	{
		const double f = sqrt((double)max_area / (double)area);
		displays[0].width = (UINT32)(displays[0].width * f);
		displays[0].height = (UINT32)(displays[0].height * f);
	}

	DISPLAY_CONTROL_MONITOR_LAYOUT layout[PR_MAX_DISPLAYS] = { 0 };
	for (size_t i = 0; i < count; i++)
	{
		const PrDisplay* d = &displays[i];
		layout[i].Flags = d->primary ? DISPLAY_CONTROL_MONITOR_PRIMARY : 0;
		layout[i].Left = d->x;
		layout[i].Top = d->y;
		layout[i].Width = d->width & ~1u; /* must be even */
		layout[i].Height = d->height;
		layout[i].Orientation = ORIENTATION_LANDSCAPE;
		layout[i].DesktopScaleFactor = d->scale;
		layout[i].DeviceScaleFactor = pr_device_scale(d->scale);
	}
	pc->layout_sent_ms = now;
	const UINT rc = pc->disp->SendMonitorLayout(pc->disp, (UINT32)count, layout);
	for (size_t i = 0; i < count; i++)
		LOG("monitor layout %ux%u%+d%+d at %u%%: %s", layout[i].Width, layout[i].Height,
		    layout[i].Left, layout[i].Top, layout[i].DesktopScaleFactor,
		    rc == CHANNEL_RC_OK ? "sent" : "failed");
	return INFINITE;
}

/* Runs on the channel's thread: record the caps and let the loop act. */
static UINT pr_disp_caps(DispClientContext* disp, UINT32 max_monitors, UINT32 a, UINT32 b)
{
	PrContext* pc = (PrContext*)disp->custom;
	pc->disp_max_monitors = max_monitors;
	pc->disp_area_a = a;
	pc->disp_area_b = b;
	atomic_store(&pc->disp_ready, true);
	atomic_store(&pc->disp_caps_new, true);
	(void)SetEvent(pc->wake);
	return CHANNEL_RC_OK;
}

/* ------------------------------------------------------------------------ */
/* Input. The app adds to a queue; the session loop sends it, since sending
 * can block and FreeRDP expects it on that thread. */

/* Bits of PrContext.held: left and right are separate. */
enum
{
	HELD_SHIFT = 0x03,
	HELD_OTHERS = 0xFC /* Ctrl, Alt, Win */
};

static UINT32 pr_modifier_bit(DWORD scancode)
{
	switch (scancode)
	{
		case RDP_SCANCODE_LSHIFT:
			return 0x01;
		case RDP_SCANCODE_RSHIFT:
			return 0x02;
		case RDP_SCANCODE_LCONTROL:
			return 0x04;
		case RDP_SCANCODE_RCONTROL:
			return 0x08;
		case RDP_SCANCODE_LMENU:
			return 0x10;
		case RDP_SCANCODE_RMENU:
			return 0x20;
		case RDP_SCANCODE_LWIN:
			return 0x40;
		case RDP_SCANCODE_RWIN:
			return 0x80;
		default:
			return 0;
	}
}

/* Scan codes for ASCII on a US keyboard, used for shortcuts and when the
 * server doesn't take Unicode key events. shift says Shift is needed. */
static BOOL pr_us_scancode(UINT32 c, DWORD* code, BOOL* shift)
{
	static const char* rows[] = { "1234567890-=", "qwertyuiop[]", "asdfghjkl;'`", "\\",
		                          "zxcvbnm,./" };
	static const char* shifted[] = { "!@#$%^&*()_+", "QWERTYUIOP{}", "ASDFGHJKL:\"~", "|",
		                             "ZXCVBNM<>?" };
	static const DWORD starts[] = { 0x02, 0x10, 0x1E, 0x2B, 0x2C };
	*shift = FALSE;
	if (c == ' ')
	{
		*code = RDP_SCANCODE_SPACE;
		return TRUE;
	}
	if (c == 0 || c > 0x7F)
		return FALSE;
	for (size_t r = 0; r < ARRAYSIZE(rows); r++)
	{
		const char* p = strchr(rows[r], (int)c);
		const char* q = strchr(shifted[r], (int)c);
		if (p || q)
		{
			*code = starts[r] + (DWORD)(p ? p - rows[r] : q - shifted[r]);
			*shift = p == NULL;
			return TRUE;
		}
	}
	return FALSE;
}

int pr_can_type(PrContext* pc, const uint16_t* utf16, size_t len)
{
	if (freerdp_settings_get_bool(pc->common.context.settings, FreeRDP_UnicodeInput))
		return 1;
	for (size_t i = 0; i < len; i++)
	{
		DWORD code = 0;
		BOOL shift = FALSE;
		if (!pr_us_scancode(utf16[i], &code, &shift))
			return 0;
	}
	return 1;
}

/* Types one UTF-16 unit; surrogate pairs go as two, as RDP expects. */
static void pr_send_char(PrContext* pc, UINT32 c)
{
	rdpInput* input = pc->common.context.input;
	const BOOL unicode =
	    freerdp_settings_get_bool(pc->common.context.settings, FreeRDP_UnicodeInput);
	DWORD code = 0;
	BOOL shift = FALSE;
	/* A shortcut such as Ctrl+C needs the key, not the character. */
	if (((pc->held & HELD_OTHERS) || !unicode) && pr_us_scancode(c, &code, &shift))
	{
		shift = shift && !(pc->held & HELD_SHIFT);
		if (shift)
			(void)freerdp_input_send_keyboard_event_ex(input, TRUE, FALSE, RDP_SCANCODE_LSHIFT);
		(void)freerdp_input_send_keyboard_event_ex(input, TRUE, FALSE, code);
		(void)freerdp_input_send_keyboard_event_ex(input, FALSE, FALSE, code);
		if (shift)
			(void)freerdp_input_send_keyboard_event_ex(input, FALSE, FALSE, RDP_SCANCODE_LSHIFT);
	}
	else if (unicode)
	{
		(void)freerdp_input_send_unicode_keyboard_event(input, 0, (UINT16)c);
		(void)freerdp_input_send_unicode_keyboard_event(input, KBD_FLAGS_RELEASE, (UINT16)c);
	}
}

static void pr_send_input(PrContext* pc, const PrInput* in)
{
	rdpInput* input = pc->common.context.input;
	switch (in->type)
	{
		case PR_INPUT_KEY:
		{
			if (in->value >= 0x7F || in->value == PR_MAC_KEY_FN)
				break;
			const DWORD vk = GetVirtualKeyCodeFromKeycode(in->value, WINPR_KEYCODE_TYPE_APPLE);
			const DWORD scancode = GetVirtualScanCodeFromVirtualKeyCode(vk, 4 /* enhanced */);
			if (scancode == 0)
				break;
			const UINT32 bit = pr_modifier_bit(scancode);
			pc->held = in->down ? pc->held | bit : pc->held & ~bit;
			(void)freerdp_input_send_keyboard_event_ex(input, in->down, in->repeat, scancode);
			break;
		}
		case PR_INPUT_CHAR:
			pr_send_char(pc, in->value);
			break;
		case PR_INPUT_MOUSE:
			(void)freerdp_input_send_mouse_event(input, (UINT16)in->value, in->x, in->y);
			break;
		case PR_INPUT_MOUSE_EXT:
			(void)freerdp_input_send_extended_mouse_event(input, (UINT16)in->value, in->x, in->y);
			break;
		case PR_INPUT_LOCKS:
			(void)freerdp_input_send_synchronize_event(input, in->value);
			break;
	}
}

/* Sends what's in the queue. Session loop's thread only. */
static void pr_service_input(PrContext* pc)
{
	EnterCriticalSection(&pc->input_lock);
	PrInput* input = pc->input;
	const size_t len = pc->input_len;
	pc->input = NULL;
	pc->input_len = pc->input_size = 0;
	LeaveCriticalSection(&pc->input_lock);
	for (size_t i = 0; i < len; i++)
		pr_send_input(pc, &input[i]);
	free(input);
}

/* Call with input_lock held. */
static void pr_queue_input(PrContext* pc, PrInput in)
{
	if (pc->input_len > 0 && in.type == PR_INPUT_MOUSE && in.value == PTR_FLAGS_MOVE)
	{
		/* Only the latest of several moves in a row matters. */
		PrInput* last = &pc->input[pc->input_len - 1];
		if (last->type == PR_INPUT_MOUSE && last->value == PTR_FLAGS_MOVE)
		{
			*last = in;
			return;
		}
	}
	if (pc->input_len == pc->input_size)
	{
		const size_t size = pc->input_size ? pc->input_size * 2 : 32;
		PrInput* grown = realloc(pc->input, size * sizeof(PrInput));
		if (!grown)
			return;
		pc->input = grown;
		pc->input_size = size;
	}
	pc->input[pc->input_len++] = in;
}

static void pr_add_input(PrContext* pc, PrInput in)
{
	EnterCriticalSection(&pc->input_lock);
	pr_queue_input(pc, in);
	LeaveCriticalSection(&pc->input_lock);
	(void)SetEvent(pc->wake);
}

/* ------------------------------------------------------------------------ */
/* Clipboard: text, pictures and files. Either side says what it has when something
 * is copied, and hands it over when asked. The callbacks run on the channel's
 * thread. */

/* The id this client gives its "PNG" format; registered ids are 0xC000 up. */
#define PR_FORMAT_PNG 0xC0D0
#define PR_FORMAT_FILES 0xC0D1
/* A registered format, which has this name on every computer. */
#define PR_FILES_NAME "FileGroupDescriptorW"
#define PR_URIS "text/uri-list"
/* Pictures and lists of files bigger than this aren't copied either way. */
#define PR_CLIP_MAX (64u * 1024u * 1024u)

/* FreeRDP's handlers for files need `custom` for themselves. */
static PrContext* pr_of_clip(CliprdrClientContext* clip)
{
	return (PrContext*)cliprdr_file_context_get_context((CliprdrFileContext*)clip->custom);
}

/* Keeps the list of files copied on the computer; takes data. */
static void pr_set_file_list(PrContext* pc, BYTE* data, size_t size)
{
	EnterCriticalSection(&pc->files_lock);
	free(pc->file_list);
	pc->file_list = data;
	pc->file_list_size = size;
	LeaveCriticalSection(&pc->files_lock);
}

typedef struct
{
	BYTE* data;
	size_t size;
} PrFileList;

static const void* pr_get_file_list(void* user, const char* format, size_t* size)
{
	const PrFileList* list = (const PrFileList*)user;
	if (strcmp(format, PR_FILES_NAME) != 0)
		return NULL;
	*size = list->size;
	return list->data;
}

/* Session loop's thread only, as the channel must not close meanwhile. */
static void pr_do_take_files(PrContext* pc)
{
	PrFileList list = { 0 };
	EnterCriticalSection(&pc->files_lock);
	list.data = pc->file_list;
	list.size = pc->file_list_size;
	pc->file_list = NULL;
	pc->file_list_size = 0;
	LeaveCriticalSection(&pc->files_lock);
	const char* types[] = { PR_URIS };
	const BOOL ok = list.data && cliprdr_file_context_set_local_clipboard_data(
	                                 pc->files, pr_get_file_list, &list, types, 1);
	free(list.data);
	if (pc->cb.took_files)
		pc->cb.took_files(pc->cb.user, ok);
}

/* Makes the list for the computer from the files' URLs, and lets it read those
 * files. */
static BYTE* pr_make_file_list(PrContext* pc, const BYTE* uris, size_t uris_size, size_t* size)
{
	BYTE* data = NULL;
	UINT32 length = 0, files_size = 0;
	FILEDESCRIPTORW* files = NULL;
	wClipboard* clipboard = uris_size <= PR_CLIP_MAX ? ClipboardCreate() : NULL;
	if (!clipboard)
		return NULL;
	if (cliprdr_file_context_update_client_data(pc->files, (const char*)uris, uris_size) &&
	    ClipboardSetData(clipboard, ClipboardRegisterFormat(clipboard, PR_URIS), uris,
	                     (UINT32)uris_size))
		files = (FILEDESCRIPTORW*)ClipboardGetData(
		    clipboard, ClipboardRegisterFormat(clipboard, PR_FILES_NAME), &files_size);
	if (files && files_size >= sizeof(FILEDESCRIPTORW) &&
	    cliprdr_serialize_file_list_ex(cliprdr_file_context_remote_get_flags(pc->files), files,
	                                   files_size / sizeof(FILEDESCRIPTORW), &data,
	                                   &length) != CHANNEL_RC_OK)
	{
		free(data);
		data = NULL;
	}
	free(files);
	ClipboardDestroy(clipboard);
	*size = length;
	return data;
}

/* Tells the server what the app's clipboard holds, if that changed. Session
 * loop's thread only. */
static void pr_service_clip(PrContext* pc)
{
	if (!pc->clip || !atomic_load(&pc->clip_ready))
		return;
	if (atomic_exchange(&pc->clip_take, false))
		pr_do_take_files(pc);
	if (!atomic_exchange(&pc->clip_offer, false))
		return;
	CLIPRDR_FORMAT formats[4] = { 0 };
	UINT32 n = 0;
	if (atomic_load(&pc->clip_has_text))
		formats[n++].formatId = CF_UNICODETEXT;
	if (atomic_load(&pc->clip_has_picture))
	{
		formats[n++].formatId = CF_DIB;
		formats[n++] = (CLIPRDR_FORMAT){ .formatId = PR_FORMAT_PNG, .formatName = "PNG" };
	}
	/* Only if the server can copy files. */
	if (atomic_load(&pc->clip_has_files) && cliprdr_file_context_current_flags(pc->files) != 0)
		formats[n++] =
		    (CLIPRDR_FORMAT){ .formatId = PR_FORMAT_FILES, .formatName = PR_FILES_NAME };
	(void)cliprdr_file_context_notify_new_client_format_list(pc->files);
	CLIPRDR_FORMAT_LIST list = { 0 };
	list.common.msgType = CB_FORMAT_LIST;
	list.numFormats = n;
	list.formats = formats;
	if (pc->clip->ClientFormatList(pc->clip, &list) != CHANNEL_RC_OK)
		LOG("clipboard: couldn't offer");
}

static UINT pr_clip_server_capabilities(CliprdrClientContext* clip,
                                        const CLIPRDR_CAPABILITIES* caps)
{
	PrContext* pc = pr_of_clip(clip);
	const BYTE* at = (const BYTE*)caps->capabilitySets;
	(void)cliprdr_file_context_remote_set_flags(pc->files, 0);
	for (UINT32 i = 0; i < caps->cCapabilitiesSets; i++)
	{
		const CLIPRDR_CAPABILITY_SET* set = (const CLIPRDR_CAPABILITY_SET*)at;
		if (set->capabilitySetType == CB_CAPSTYPE_GENERAL)
			(void)cliprdr_file_context_remote_set_flags(
			    pc->files, ((const CLIPRDR_GENERAL_CAPABILITY_SET*)set)->generalFlags);
		at += set->capabilitySetLength;
	}
	return CHANNEL_RC_OK;
}

static UINT pr_clip_monitor_ready(CliprdrClientContext* clip, const CLIPRDR_MONITOR_READY* ready)
{
	WINPR_UNUSED(ready);
	PrContext* pc = pr_of_clip(clip);
	CLIPRDR_GENERAL_CAPABILITY_SET general = { 0 };
	general.capabilitySetType = CB_CAPSTYPE_GENERAL;
	general.capabilitySetLength = CB_CAPSTYPE_GENERAL_LEN;
	general.version = CB_CAPS_VERSION_2;
	general.generalFlags = CB_USE_LONG_FORMAT_NAMES | cliprdr_file_context_current_flags(pc->files);
	CLIPRDR_CAPABILITIES caps = { 0 };
	caps.cCapabilitiesSets = 1;
	caps.capabilitySets = (CLIPRDR_CAPABILITY_SET*)&general;
	const UINT rc = clip->ClientCapabilities(clip, &caps);
	if (rc != CHANNEL_RC_OK)
		return rc;
	/* The server waits for a first list, even an empty one. */
	atomic_store(&pc->clip_offer, true);
	atomic_store(&pc->clip_ready, true);
	(void)SetEvent(pc->wake);
	return CHANNEL_RC_OK;
}

/* Asks for the latest copy, if there's something to ask for. */
static UINT pr_clip_fetch(PrContext* pc, CliprdrClientContext* clip)
{
	if (pc->fetch_format == 0)
		return CHANNEL_RC_OK;
	CLIPRDR_FORMAT_DATA_REQUEST request = { 0 };
	request.common.msgType = CB_FORMAT_DATA_REQUEST;
	request.requestedFormatId = pc->fetch_format;
	pc->fetch_waiting = TRUE;
	return clip->ClientFormatDataRequest(clip, &request);
}

static UINT pr_clip_server_format_list(CliprdrClientContext* clip, const CLIPRDR_FORMAT_LIST* list)
{
	PrContext* pc = pr_of_clip(clip);
	/* What was copied before can't be fetched any more. */
	(void)cliprdr_file_context_notify_new_server_format_list(pc->files);
	pr_set_file_list(pc, NULL, 0);
	CLIPRDR_FORMAT_LIST_RESPONSE response = { 0 };
	response.common.msgType = CB_FORMAT_LIST_RESPONSE;
	response.common.msgFlags = CB_RESPONSE_OK;
	const UINT rc = clip->ClientFormatListResponse(clip, &response);
	if (rc != CHANNEL_RC_OK)
		return rc;

	BOOL text = FALSE;
	UINT32 png = 0, dib = 0, files = 0;
	for (UINT32 i = 0; i < list->numFormats; i++)
	{
		const CLIPRDR_FORMAT* f = &list->formats[i];
		if (f->formatId == CF_UNICODETEXT)
			text = TRUE;
		else if (f->formatId == CF_DIB || (f->formatId == CF_DIBV5 && !dib))
			dib = f->formatId;
		else if (f->formatName && strcmp(f->formatName, "PNG") == 0)
			png = f->formatId;
		else if (f->formatName && strcmp(f->formatName, PR_FILES_NAME) == 0 &&
		         cliprdr_file_context_current_flags(pc->files) != 0)
			files = f->formatId;
	}
	/* Text that comes with a picture, such as cells of a spreadsheet, is what
	 * the user is after. */
	pc->fetch_format = files ? files : text ? CF_UNICODETEXT : png ? png : dib;
	pc->fetch_kind = files  ? PR_CLIP_FILES
	                 : text ? PR_CLIP_TEXT
	                 : png  ? PR_CLIP_PNG
	                        : PR_CLIP_DIB;
	/* Answers don't say which format they carry: if one is still due, skip it
	 * when it comes and ask for this copy then. */
	pc->fetch_stale = pc->fetch_waiting;
	return pc->fetch_waiting ? CHANNEL_RC_OK : pr_clip_fetch(pc, clip);
}

static UINT pr_clip_server_data_response(CliprdrClientContext* clip,
                                         const CLIPRDR_FORMAT_DATA_RESPONSE* response)
{
	PrContext* pc = pr_of_clip(clip);
	if (!pc->fetch_waiting)
		return CHANNEL_RC_OK;
	pc->fetch_waiting = FALSE;
	if (pc->fetch_stale)
	{
		pc->fetch_stale = FALSE;
		return pr_clip_fetch(pc, clip);
	}
	const BYTE* data = response->requestedFormatData;
	size_t size = response->common.dataLen;
	if (!(response->common.msgFlags & CB_RESPONSE_OK) || !data)
		return CHANNEL_RC_OK;
	if (pc->fetch_kind == PR_CLIP_TEXT)
	{
		const size_t max = size - size % 2;
		size = 0;
		while (size < max && (data[size] || data[size + 1]))
			size += 2;
	}
	else if (size > PR_CLIP_MAX)
	{
		LOG("clipboard: what was copied is too big");
		return CHANNEL_RC_OK;
	}
	if (pc->fetch_kind == PR_CLIP_FILES)
	{
		BYTE* copy = size > 0 ? malloc(size) : NULL;
		if (!copy)
			return CHANNEL_RC_OK;
		memcpy(copy, data, size);
		pr_set_file_list(pc, copy, size);
	}
	if (size > 0)
		pc->cb.copied(pc->cb.user, pc->fetch_kind, data, size);
	return CHANNEL_RC_OK;
}

static UINT pr_clip_server_data_request(CliprdrClientContext* clip,
                                        const CLIPRDR_FORMAT_DATA_REQUEST* request)
{
	PrContext* pc = pr_of_clip(clip);
	const UINT32 format = request->requestedFormatId;
	const BOOL picture = format == CF_DIB || format == PR_FORMAT_PNG;
	size_t size = 0;
	BYTE* data = NULL;
	if (format == CF_UNICODETEXT && atomic_load(&pc->clip_has_text))
	{
		data = pc->cb.paste(pc->cb.user, PR_CLIP_TEXT, &size);
		BYTE* ended = data ? realloc(data, size + 2) : NULL;
		if (ended)
		{
			ended[size++] = 0;
			ended[size++] = 0;
		}
		else
			free(data);
		data = ended;
	}
	else if (picture && atomic_load(&pc->clip_has_picture))
		data = pc->cb.paste(pc->cb.user, format == CF_DIB ? PR_CLIP_DIB : PR_CLIP_PNG, &size);
	else if (format == PR_FORMAT_FILES && atomic_load(&pc->clip_has_files))
	{
		size_t uris_size = 0;
		BYTE* uris = pc->cb.paste(pc->cb.user, PR_CLIP_FILES, &uris_size);
		data = uris ? pr_make_file_list(pc, uris, uris_size, &size) : NULL;
		free(uris);
	}
	if (data && (size > UINT32_MAX || (picture && size > PR_CLIP_MAX)))
	{
		free(data);
		data = NULL;
	}

	CLIPRDR_FORMAT_DATA_RESPONSE response = { 0 };
	response.common.msgType = CB_FORMAT_DATA_RESPONSE;
	response.common.msgFlags = data ? CB_RESPONSE_OK : CB_RESPONSE_FAIL;
	response.common.dataLen = data ? (UINT32)size : 0;
	response.requestedFormatData = data;
	const UINT rc = clip->ClientFormatDataResponse(clip, &response);
	free(data);
	return rc;
}

/* ------------------------------------------------------------------------ */
/* Video. Servers may send H.264, which the Mac's decoder handles. Not every
 * decoder copes: some hold pictures back, which leaves the desktop a step
 * behind. Then connect again and do without. */

/* A decoder that fails this soon isn't going to work, and neither is one that
 * fails twice. */
#define PR_VIDEO_TRIAL_MS 10000

static void pr_decode_result(RdpgfxClientContext* gfx, UINT16 codec,
                             const FREERDP_DECODE_RESULT* result, UINT64 ns)
{
	PrContext* pc = pr_ctx(((rdpGdi*)gfx->custom)->context);
	if (pc->decode_result)
		pc->decode_result(gfx, codec, result, ns);
	/* RDP sends whole pictures, so each should come out at once. */
	if (result->status == FREERDP_DECODE_PICTURE || atomic_exchange(&pc->video_failed, true))
		return;
	LOG("video: %s %s", result->backend ? result->backend : "the decoder",
	    result->status == FREERDP_DECODE_NO_PICTURE ? "holds pictures back" : "failed");
	(void)SetEvent(pc->wake);
}

/* Whether to offer H.264. */
static BOOL pr_set_video(PrContext* pc, BOOL on)
{
	rdpSettings* settings = pc->common.context.settings;
	pc->video = on;
	return freerdp_settings_set_bool(settings, FreeRDP_GfxH264, on) &&
	       freerdp_settings_set_bool(settings, FreeRDP_GfxAVC444, on) &&
	       freerdp_settings_set_bool(settings, FreeRDP_GfxAVC444v2, on);
}

/* ------------------------------------------------------------------------ */
/* Channels */

static void pr_on_channel_connected(void* context, const ChannelConnectedEventArgs* e)
{
	PrContext* pc = (PrContext*)context;
	if (strcmp(e->name, DISP_DVC_CHANNEL_NAME) == 0)
	{
		pc->disp = (DispClientContext*)e->pInterface;
		pc->disp->custom = pc;
		pc->disp->DisplayControlCaps = pr_disp_caps;
	}
	else if (strcmp(e->name, CLIPRDR_SVC_CHANNEL_NAME) == 0)
	{
		pc->clip = (CliprdrClientContext*)e->pInterface;
		pc->fetch_format = 0;
		pc->fetch_waiting = pc->fetch_stale = FALSE;
		(void)cliprdr_file_context_clear(pc->files);
		(void)cliprdr_file_context_init(pc->files, pc->clip); /* sets custom */
		pc->clip->ServerCapabilities = pr_clip_server_capabilities;
		pc->clip->MonitorReady = pr_clip_monitor_ready;
		pc->clip->ServerFormatList = pr_clip_server_format_list;
		pc->clip->ServerFormatDataRequest = pr_clip_server_data_request;
		pc->clip->ServerFormatDataResponse = pr_clip_server_data_response;
	}
	else
	{
		freerdp_client_OnChannelConnectedEventHandler(context, e);
		RdpgfxClientContext* gfx = (RdpgfxClientContext*)e->pInterface;
		if (strcmp(e->name, RDPGFX_DVC_CHANNEL_NAME) == 0 && gfx->custom)
		{
			pc->decode_result = gfx->DecodeResult;
			gfx->DecodeResult = pr_decode_result;
		}
	}
}

static void pr_on_channel_disconnected(void* context, const ChannelDisconnectedEventArgs* e)
{
	PrContext* pc = (PrContext*)context;
	if (strcmp(e->name, DISP_DVC_CHANNEL_NAME) == 0)
	{
		pc->disp = NULL;
		atomic_store(&pc->disp_ready, false);
	}
	else if (strcmp(e->name, CLIPRDR_SVC_CHANNEL_NAME) == 0)
	{
		/* Ends downloads, and takes their files off the disk. */
		(void)cliprdr_file_context_uninit(pc->files, pc->clip);
		pr_set_file_list(pc, NULL, 0);
		pc->clip = NULL;
		atomic_store(&pc->clip_ready, false);
	}
	else
		freerdp_client_OnChannelDisconnectedEventHandler(context, e);
}

/* ------------------------------------------------------------------------ */
/* Connection callbacks */

static BOOL pr_pre_connect(freerdp* instance)
{
	rdpContext* context = instance->context;
	rdpSettings* settings = context->settings;
	/* What the Linux and Android apps say too: servers are known to work with it. */
	if (!freerdp_settings_set_uint32(settings, FreeRDP_OsMajorType, OSMAJORTYPE_UNIX))
		return FALSE;
	if (!freerdp_settings_set_uint32(settings, FreeRDP_OsMinorType, OSMINORTYPE_UNSPECIFIED))
		return FALSE;
	if (PubSub_SubscribeChannelConnected(context->pubSub, pr_on_channel_connected) < 0)
		return FALSE;
	if (PubSub_SubscribeChannelDisconnected(context->pubSub, pr_on_channel_disconnected) < 0)
		return FALSE;
	return TRUE;
}

static BOOL pr_post_connect(freerdp* instance)
{
	rdpContext* context = instance->context;
	/* What Core Graphics and Metal take without converting. */
	if (!gdi_init(instance, PIXEL_FORMAT_BGRX32))
		return FALSE;

	rdpPointer pointer = { 0 };
	pointer.size = sizeof(PrPointer);
	pointer.New = pr_pointer_new;
	pointer.Free = pr_pointer_free;
	pointer.Set = pr_pointer_set;
	pointer.SetNull = pr_pointer_set_null;
	pointer.SetDefault = pr_pointer_set_default;
	pointer.SetPosition = pr_pointer_set_position;
	graphics_register_pointer(context->graphics, &pointer);

	context->update->BeginPaint = pr_begin_paint;
	context->update->EndPaint = pr_end_paint;
	context->update->DesktopResize = pr_desktop_resize;

	PrContext* pc = pr_ctx(context);
	pc->cb.connected(pc->cb.user);
	pr_send_frame(pc, 0, 0, context->gdi->width, context->gdi->height);
	return TRUE;
}

static void pr_post_disconnect(freerdp* instance)
{
	if (!instance || !instance->context)
		return;
	PubSub_UnsubscribeChannelConnected(instance->context->pubSub, pr_on_channel_connected);
	PubSub_UnsubscribeChannelDisconnected(instance->context->pubSub, pr_on_channel_disconnected);
	gdi_free(instance);
}

static const char* pr_str(const char* s)
{
	return s ? s : "";
}

static DWORD pr_verify_certificate(freerdp* instance, const char* host, UINT16 port,
                                   const char* common_name, const char* subject,
                                   const char* issuer, const char* fingerprint, DWORD flags)
{
	WINPR_UNUSED(subject);
	PrContext* pc = pr_ctx(instance->context);
	return pc->cb.verify_cert(pc->cb.user, pr_str(host), port, pr_str(common_name), pr_str(issuer),
	                          pr_str(fingerprint), 0, "", flags);
}

static DWORD pr_verify_changed_certificate(freerdp* instance, const char* host, UINT16 port,
                                           const char* common_name, const char* subject,
                                           const char* issuer, const char* new_fingerprint,
                                           const char* old_subject, const char* old_issuer,
                                           const char* old_fingerprint, DWORD flags)
{
	WINPR_UNUSED(subject);
	WINPR_UNUSED(old_subject);
	WINPR_UNUSED(old_issuer);
	PrContext* pc = pr_ctx(instance->context);
	return pc->cb.verify_cert(pc->cb.user, pr_str(host), port, pr_str(common_name), pr_str(issuer),
	                          pr_str(new_fingerprint), 1, pr_str(old_fingerprint), flags);
}

static void pr_forget_sign_in(PrContext* pc)
{
	if (pc->password)
		SecureZeroMemory(pc->password, strlen(pc->password));
	free(pc->username);
	free(pc->password);
	free(pc->domain);
	pc->username = pc->password = pc->domain = NULL;
}

static BOOL pr_authenticate(freerdp* instance, char** username, char** password, char** domain,
                            rdp_auth_reason reason)
{
	PrContext* pc = pr_ctx(instance->context);
	/* Smart cards and security keys aren't supported here. */
	if (reason == AUTH_SMARTCARD_PIN || reason == AUTH_FIDO_PIN)
		return FALSE;
	if (*username && **username && *password && **password)
		return TRUE;
	if (pc->reconnecting && pc->password)
	{
		free(*username);
		free(*password);
		free(*domain);
		*username = _strdup(pc->username);
		*password = _strdup(pc->password);
		*domain = _strdup(pc->domain);
		return *username && *password && *domain;
	}

	char user_buf[512] = { 0 }, pass_buf[512] = { 0 }, dom_buf[512] = { 0 };
	if (!pc->cb.authenticate(pc->cb.user, pr_str(*username), pr_str(*domain), user_buf,
	                         sizeof(user_buf), pass_buf, sizeof(pass_buf), dom_buf,
	                         sizeof(dom_buf)))
		return FALSE;

	free(*username);
	free(*password);
	free(*domain);
	*username = _strdup(user_buf);
	*password = _strdup(pass_buf);
	*domain = _strdup(dom_buf);
	pr_forget_sign_in(pc);
	pc->username = _strdup(user_buf);
	pc->password = _strdup(pass_buf);
	pc->domain = _strdup(dom_buf);
	SecureZeroMemory(pass_buf, sizeof(pass_buf));
	return *username && *password && *domain && pc->username && pc->password && pc->domain;
}

/* The settings are back to what they were before connecting. */
static BOOL pr_redirect(freerdp* instance)
{
	PrContext* pc = pr_ctx(instance->context);
	return pr_set_video(pc, pc->video);
}

static BOOL pr_client_new(freerdp* instance, rdpContext* context)
{
	WINPR_UNUSED(context);
	instance->PreConnect = pr_pre_connect;
	instance->PostConnect = pr_post_connect;
	instance->PostDisconnect = pr_post_disconnect;
	instance->VerifyCertificateEx = pr_verify_certificate;
	instance->VerifyChangedCertificateEx = pr_verify_changed_certificate;
	instance->AuthenticateEx = pr_authenticate;
	instance->LoadChannels = freerdp_client_load_channels;
	instance->Redirect = pr_redirect;
	return TRUE;
}

static void pr_client_free(freerdp* instance, rdpContext* context)
{
	WINPR_UNUSED(instance);
	PrContext* pc = pr_ctx(context);
	if (!pc)
		return;
	if (pc->resize_lock_ready)
		DeleteCriticalSection(&pc->resize_lock);
	pc->resize_lock_ready = FALSE;
	if (pc->input_lock_ready)
		DeleteCriticalSection(&pc->input_lock);
	pc->input_lock_ready = FALSE;
	free(pc->input);
	pc->input = NULL;
	cliprdr_file_context_free(pc->files);
	pc->files = NULL;
	free(pc->file_list);
	pc->file_list = NULL;
	if (pc->files_lock_ready)
		DeleteCriticalSection(&pc->files_lock);
	pc->files_lock_ready = FALSE;
	pr_forget_sign_in(pc);
	if (pc->wake)
		(void)CloseHandle(pc->wake);
	pc->wake = NULL;
}

/* ------------------------------------------------------------------------ */
/* API; see session.h */

PrContext* pr_new(int argc, char** argv, int video, const PrCallbacks* cb)
{
	RDP_CLIENT_ENTRY_POINTS ep = { 0 };
	ep.Version = RDP_CLIENT_INTERFACE_VERSION;
	ep.Size = sizeof(RDP_CLIENT_ENTRY_POINTS_V1);
	ep.ContextSize = sizeof(PrContext);
	ep.ClientNew = pr_client_new;
	ep.ClientFree = pr_client_free;

	rdpContext* context = freerdp_client_context_new(&ep);
	if (!context)
		return NULL;
	PrContext* pc = pr_ctx(context);
	pc->cb = *cb;
	pc->wake = CreateEvent(NULL, TRUE, FALSE, NULL);
	InitializeCriticalSection(&pc->resize_lock);
	pc->resize_lock_ready = TRUE;
	InitializeCriticalSection(&pc->input_lock);
	pc->input_lock_ready = TRUE;
	InitializeCriticalSection(&pc->files_lock);
	pc->files_lock_ready = TRUE;
	pc->files = cliprdr_file_context_new(pc);
	if (!pc->files || !cliprdr_file_context_set_locally_available(pc->files, TRUE))
	{
		freerdp_client_context_free(context);
		return NULL;
	}

	int status = freerdp_client_settings_parse_command_line(context->settings, argc, argv, FALSE);
	if (status != 0 || !pc->wake || !pr_set_video(pc, video && !atomic_load(&g_no_video)))
	{
		freerdp_client_context_free(context);
		return NULL;
	}
	return pc;
}

void pr_free(PrContext* pc)
{
	if (pc)
		freerdp_client_context_free(&pc->common.context);
}

void pr_stop(PrContext* pc)
{
	atomic_store(&pc->stop, true);
	(void)freerdp_abort_connect_context(&pc->common.context);
	(void)SetEvent(pc->wake);
}

/* Whether the session ended because the connection was lost, rather than the
 * server or the user ending it. */
static BOOL pr_dropped(PrContext* pc)
{
	const UINT32 info = freerdp_error_info(pc->common.context.instance);
	return (info == ERRINFO_SUCCESS || info == ERRINFO_GRAPHICS_SUBSYSTEM_FAILED) &&
	       freerdp_get_last_error(&pc->common.context) != FREERDP_ERROR_CONNECT_CANCELLED;
}

/* Trying these again could lock the account. */
static BOOL pr_refused(UINT32 error)
{
	switch (error)
	{
		case FREERDP_ERROR_CONNECT_LOGON_FAILURE:
		case FREERDP_ERROR_CONNECT_CLIENT_REVOKED:
		case FREERDP_ERROR_CONNECT_WRONG_PASSWORD:
		case FREERDP_ERROR_CONNECT_ACCESS_DENIED:
		case FREERDP_ERROR_CONNECT_ACCOUNT_RESTRICTION:
		case FREERDP_ERROR_CONNECT_ACCOUNT_LOCKED_OUT:
		case FREERDP_ERROR_CONNECT_ACCOUNT_DISABLED:
		case FREERDP_ERROR_CONNECT_ACCOUNT_EXPIRED:
		case FREERDP_ERROR_CONNECT_PASSWORD_EXPIRED:
		case FREERDP_ERROR_CONNECT_PASSWORD_MUST_CHANGE:
		case FREERDP_ERROR_CONNECT_PASSWORD_CERTAINLY_EXPIRED:
		case FREERDP_ERROR_CONNECT_LOGON_TYPE_NOT_GRANTED:
		case FREERDP_ERROR_CONNECT_NO_OR_MISSING_CREDENTIALS:
		case FREERDP_ERROR_CONNECT_CANCELLED:
			return TRUE;
		default:
			return FALSE;
	}
}

/* Connects again, for as long as the app wants to try. Returns 0 once
 * connected, or the error to end with. */
static UINT32 pr_reconnect(PrContext* pc)
{
	rdpContext* context = &pc->common.context;
	const UINT32 dropped = freerdp_get_last_error(context);
	pc->reconnecting = TRUE;
	const BOOL failed = atomic_load(&pc->video_failed);
	/* If it dropped this early, the decoder may be why. */
	const BOOL give_up = GetTickCount64() - pc->connected_ms < PR_VIDEO_TRIAL_MS ||
	                     (failed && pc->video_failed_before);
	pc->video_failed_before |= failed;
	if (give_up)
	{
		if (failed)
			atomic_store(&g_no_video, true);
		(void)pr_set_video(pc, FALSE);
	}
	LOG("%s%s", failed ? "connecting again for the video" : "the connection was lost",
	    give_up ? ", without H.264" : "");
	for (int first = 1; pc->cb.retry(pc->cb.user, first) && !atomic_load(&pc->stop); first = 0)
	{
		freerdp_set_last_error_ex(context, FREERDP_ERROR_SUCCESS, __func__, __FILE__, __LINE__);
		if (freerdp_reconnect(context->instance))
		{
			/* What was done meanwhile was for a desktop that wasn't there. */
			EnterCriticalSection(&pc->input_lock);
			pc->input_len = 0;
			LeaveCriticalSection(&pc->input_lock);
			pc->held = 0;
			atomic_store(&pc->video_failed, false);
			freerdp_set_last_error_ex(context, FREERDP_ERROR_SUCCESS, __func__, __FILE__, __LINE__);
			pc->connected_ms = GetTickCount64();
			LOG("connected again");
			pc->cb.connected(pc->cb.user);
			return 0;
		}
		const UINT32 error = freerdp_get_last_error(context);
		LOG("connecting again failed: %s", pr_error_name(error));
		if (pr_refused(error))
			return error;
	}
	return dropped ? dropped : FREERDP_ERROR_CONNECT_TRANSPORT_FAILED;
}

int pr_start_on(PrContext* pc, const PrDisplay* displays, size_t count)
{
	rdpSettings* settings = pc->common.context.settings;
	rdpMonitor monitors[PR_MAX_DISPLAYS] = { 0 };
	if (!pr_displays_ok(displays, count))
		return 0;
	INT32 left = 0, top = 0, right = 0, bottom = 0;
	for (size_t i = 0; i < count; i++)
	{
		const PrDisplay* d = &displays[i];
		monitors[i].x = d->x;
		monitors[i].y = d->y;
		monitors[i].width = (INT32)d->width;
		monitors[i].height = (INT32)d->height;
		monitors[i].is_primary = d->primary != 0;
		monitors[i].attributes.orientation = ORIENTATION_LANDSCAPE;
		monitors[i].attributes.desktopScaleFactor = d->scale;
		monitors[i].attributes.deviceScaleFactor = pr_device_scale(d->scale);
		left = MIN(left, d->x);
		top = MIN(top, d->y);
		right = MAX(right, d->x + (INT32)d->width);
		bottom = MAX(bottom, d->y + (INT32)d->height);
	}
	return freerdp_settings_set_bool(settings, FreeRDP_UseMultimon, TRUE) &&
	       freerdp_settings_set_bool(settings, FreeRDP_HasMonitorAttributes, TRUE) &&
	       freerdp_settings_set_uint32(settings, FreeRDP_DesktopWidth, (UINT32)(right - left)) &&
	       freerdp_settings_set_uint32(settings, FreeRDP_DesktopHeight, (UINT32)(bottom - top)) &&
	       freerdp_settings_set_monitor_def_array_sorted(settings, monitors, count);
}

uint32_t pr_run(PrContext* pc)
{
	rdpContext* context = &pc->common.context;
	freerdp* instance = context->instance;

	if (atomic_load(&pc->stop))
		return 0;
	if (!freerdp_connect(instance))
	{
		const uint32_t error = freerdp_get_last_error(context);
		freerdp_disconnect(instance);
		if (atomic_load(&pc->stop))
			return 0;
		return error ? error : 0xFFFFFFFF;
	}
	pc->connected_ms = GetTickCount64();

	uint32_t lost = 0;
	while (!atomic_load(&pc->stop) && !freerdp_shall_disconnect_context(context))
	{
		HANDLE handles[MAXIMUM_WAIT_OBJECTS] = { 0 };
		DWORD count = freerdp_get_event_handles(context, handles, ARRAYSIZE(handles) - 1);
		if (count == 0)
			break;
		handles[count++] = pc->wake;

		/* A resize waiting for its turn sets how long we may sleep. */
		const DWORD timeout = pr_service_layout(pc);
		if (WaitForMultipleObjects(count, handles, FALSE, timeout) == WAIT_FAILED)
			break;
		if (WaitForSingleObject(pc->wake, 0) == WAIT_OBJECT_0)
			(void)ResetEvent(pc->wake);
		pr_service_clip(pc);
		pr_service_input(pc);
		if (atomic_load(&pc->stop))
			break;
		const BOOL alive = freerdp_check_event_handles(context);
		if (alive && !atomic_load(&pc->video_failed))
			continue;
		if (!alive && !pr_dropped(pc))
			break;
		lost = pr_reconnect(pc);
		if (lost)
			break;
	}

	const uint32_t error =
	    atomic_load(&pc->stop) ? 0 : lost ? lost : freerdp_get_last_error(context);
	freerdp_disconnect(instance);
	return error;
}

uint32_t pr_error_info(PrContext* pc)
{
	return freerdp_error_info(pc->common.context.instance);
}

const char* pr_error_name(uint32_t code)
{
	return pr_str(freerdp_get_last_error_name(code));
}

const char* pr_error_info_name(uint32_t code)
{
	return pr_str(freerdp_get_error_info_name(code));
}

void pr_lay_out(PrContext* pc, const PrDisplay* displays, size_t count)
{
	if (!pr_displays_ok(displays, count))
		return;
	EnterCriticalSection(&pc->resize_lock);
	if (pc->display_count != count || memcmp(pc->displays, displays, count * sizeof(*displays)) != 0)
	{
		memcpy(pc->displays, displays, count * sizeof(*displays));
		pc->display_count = count;
		pc->resize_pending = TRUE;
	}
	LeaveCriticalSection(&pc->resize_lock);
	(void)SetEvent(pc->wake);
}

void pr_take_files(PrContext* pc)
{
	atomic_store(&pc->clip_take, true);
	(void)SetEvent(pc->wake);
}

void pr_offer_clip(PrContext* pc, int has_text, int has_picture, int has_files)
{
	atomic_store(&pc->clip_has_files, has_files != 0);
	atomic_store(&pc->clip_has_text, has_text != 0);
	atomic_store(&pc->clip_has_picture, has_picture != 0);
	atomic_store(&pc->clip_offer, true);
	(void)SetEvent(pc->wake);
}

void pr_key(PrContext* pc, int down, int repeat, uint32_t key)
{
	pr_add_input(pc, (PrInput){ .type = PR_INPUT_KEY,
	                            .down = down != 0,
	                            .repeat = repeat != 0,
	                            .value = key });
}

void pr_text(PrContext* pc, const uint16_t* utf16, size_t len)
{
	EnterCriticalSection(&pc->input_lock);
	for (size_t i = 0; i < len; i++)
		pr_queue_input(pc, (PrInput){ .type = PR_INPUT_CHAR, .value = utf16[i] });
	LeaveCriticalSection(&pc->input_lock);
	(void)SetEvent(pc->wake);
}

void pr_mouse(PrContext* pc, uint16_t flags, uint16_t x, uint16_t y)
{
	pr_add_input(pc, (PrInput){ .type = PR_INPUT_MOUSE, .value = flags, .x = x, .y = y });
}

void pr_mouse_ext(PrContext* pc, uint16_t flags, uint16_t x, uint16_t y)
{
	pr_add_input(pc, (PrInput){ .type = PR_INPUT_MOUSE_EXT, .value = flags, .x = x, .y = y });
}

void pr_locks(PrContext* pc, uint32_t flags)
{
	pr_add_input(pc, (PrInput){ .type = PR_INPUT_LOCKS, .value = flags });
}
