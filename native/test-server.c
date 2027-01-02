/* A pretend computer to test the app with: it draws a picture, says on stdout
 * what it's told, and copies and pastes text and files. It listens on this computer only,
 * and takes any user name. It isn't part of the app.
 *
 *   test-server PORT CERTIFICATE KEY
 *
 * Ctrl+C copies "Hello from the computer", Ctrl+F copies a file and a folder with
 * a file, and Ctrl+V pastes text or files. Clicks leave a mark. The desktop follows
 * the app's displays, each with a picture of its own. */

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <freerdp/channels/channels.h>
#include <freerdp/channels/cliprdr.h>
#include <freerdp/channels/disp.h>
#include <freerdp/channels/drdynvc.h>
#include <freerdp/channels/wtsvc.h>
#include <freerdp/codec/color.h>
#include <freerdp/freerdp.h>
#include <freerdp/listener.h>
#include <freerdp/server/cliprdr.h>
#include <freerdp/server/disp.h>
#include <freerdp/utils/cliprdr_utils.h>
#include <winpr/crt.h>
#include <winpr/ssl.h>
#include <winpr/synch.h>
#include <winpr/thread.h>
#include <winpr/user.h>
#include <winpr/winsock.h>
#include <winpr/wtsapi.h>

#define SAY(...) (printf(__VA_ARGS__), printf("\n"), fflush(stdout))
#define TILE 64

static const char *g_cert, *g_key;
static const char g_text[] = "Hello from the computer";

typedef struct
{
	rdpContext context;
	HANDLE vcm;
	CliprdrServerContext* clip;
	BOOL active, ctrl;
	UINT32 app_files; /* the app's format for files, if it offers some */
	DispServerContext* disp;
	BOOL disp_open;
	/* The displays, from the desktop's top left corner. */
	RECTANGLE_16 displays[16];
	UINT32 display_count;
	/* The same, of a layout that came on the channel's thread. Hold lock. */
	CRITICAL_SECTION lock;
	HANDLE laid_out;
	RECTANGLE_16 next[16];
	UINT32 next_count;
} Peer;

/* -- Picture ---------------------------------------------------------------- */

/* A sky over hills, so that a picture upside down or in the wrong colours shows. */
static void pixel(BYTE* p, UINT32 x, UINT32 y, UINT32 w, UINT32 h)
{
	const double v = (double)y / h, u = (double)x / w;
	const double hill = 0.72 + 0.10 * (u - 0.4) * (u - 0.4) * 4 - (u > 0.55 ? (u - 0.55) * 0.35 : 0);
	int r, g, b;
	if (x < 4 || y < 4 || x >= w - 4 || y >= h - 4)
		r = 255, g = 196, b = 0; /* an edge, to see that nothing is cut off */
	else if (v > hill)
		r = 40, g = (int)(150 - 90 * (v - hill) / (1 - hill)), b = 80;
	else
		r = (int)(40 + 190 * v), g = (int)(90 + 110 * v), b = 200;
	p[0] = (BYTE)b, p[1] = (BYTE)g, p[2] = (BYTE)r, p[3] = 0xFF;
}

static BOOL send_area(rdpContext* context, UINT32 left, UINT32 top, UINT32 width, UINT32 height,
                      const BYTE* pixels)
{
	SURFACE_BITS_COMMAND cmd = { 0 };
	cmd.cmdType = CMDTYPE_SET_SURFACE_BITS;
	cmd.destLeft = left;
	cmd.destTop = top;
	cmd.destRight = left + width;
	cmd.destBottom = top + height;
	cmd.bmp.bpp = 32;
	cmd.bmp.width = (UINT16)width;
	cmd.bmp.height = (UINT16)height;
	cmd.bmp.bitmapDataLength = width * height * 4;
	cmd.bmp.bitmapData = (BYTE*)pixels;
	return context->update->SurfaceBits(context, &cmd);
}

static BOOL draw(rdpContext* context)
{
	const Peer* peer = (const Peer*)context;
	BYTE tile[TILE * TILE * 4];
	for (UINT32 i = 0; i < peer->display_count; i++)
	{
		const RECTANGLE_16* d = &peer->displays[i];
		const UINT32 w = d->right - d->left, h = d->bottom - d->top;
		for (UINT32 top = 0; top < h; top += TILE)
		{
			for (UINT32 left = 0; left < w; left += TILE)
			{
				const UINT32 tw = MIN(TILE, w - left), th = MIN(TILE, h - top);
				/* Raw pictures go from the bottom up. */
				for (UINT32 y = 0; y < th; y++)
					for (UINT32 x = 0; x < tw; x++)
						pixel(&tile[((th - 1 - y) * tw + x) * 4], left + x, top + y, w, h);
				if (!send_area(context, d->left + left, d->top + top, tw, th, tile))
					return FALSE;
			}
		}
	}
	return TRUE;
}

static BOOL mark(rdpContext* context, UINT32 x, UINT32 y)
{
	BYTE white[16 * 16 * 4];
	memset(white, 0xFF, sizeof(white));
	const UINT32 w = freerdp_settings_get_uint32(context->settings, FreeRDP_DesktopWidth);
	const UINT32 h = freerdp_settings_get_uint32(context->settings, FreeRDP_DesktopHeight);
	return send_area(context, MIN(x > 8 ? x - 8 : 0, w - 16), MIN(y > 8 ? y - 8 : 0, h - 16), 16, 16,
	                 white);
}

/* -- Clipboard -------------------------------------------------------------- */

#define FILES_FORMAT 0xC123
#define FILES_NAME "FileGroupDescriptorW"

static const struct
{
	const char *name, *text;
} g_files[] = { { "hello.txt", "Hello from a file" },
	            { "folder", NULL },
	            { "folder\\inner.txt", "Hello from a folder" } };

static UINT send_file_list(CliprdrServerContext* clip)
{
	FILEDESCRIPTORW files[ARRAYSIZE(g_files)] = { 0 };
	for (size_t i = 0; i < ARRAYSIZE(g_files); i++)
	{
		files[i].dwFlags = FD_ATTRIBUTES | FD_FILESIZE;
		files[i].dwFileAttributes = g_files[i].text ? FILE_ATTRIBUTE_NORMAL : FILE_ATTRIBUTE_DIRECTORY;
		files[i].nFileSizeLow = g_files[i].text ? (DWORD)strlen(g_files[i].text) : 0;
		for (size_t c = 0; g_files[i].name[c]; c++)
			files[i].cFileName[c] = (WCHAR)g_files[i].name[c];
	}
	BYTE* data = NULL;
	UINT32 size = 0;
	if (cliprdr_serialize_file_list(files, ARRAYSIZE(files), &data, &size) != CHANNEL_RC_OK)
		return ERROR_INTERNAL_ERROR;
	CLIPRDR_FORMAT_DATA_RESPONSE response = { 0 };
	response.common.msgType = CB_FORMAT_DATA_RESPONSE;
	response.common.msgFlags = CB_RESPONSE_OK;
	response.common.dataLen = size;
	response.requestedFormatData = data;
	const UINT rc = clip->ServerFormatDataResponse(clip, &response);
	free(data);
	return rc;
}

/* The app reads one of g_files. */
static UINT clip_contents_request(CliprdrServerContext* clip,
                                  const CLIPRDR_FILE_CONTENTS_REQUEST* request)
{
	const UINT32 i = request->listIndex;
	const char* text = i < ARRAYSIZE(g_files) ? g_files[i].text : NULL;
	const UINT64 length = text ? strlen(text) : 0;
	CLIPRDR_FILE_CONTENTS_RESPONSE response = { 0 };
	response.common.msgType = CB_FILECONTENTS_RESPONSE;
	response.common.msgFlags = text ? CB_RESPONSE_OK : CB_RESPONSE_FAIL;
	response.streamId = request->streamId;
	if (text && (request->dwFlags & FILECONTENTS_SIZE))
	{
		response.cbRequested = sizeof(length);
		response.requestedData = (const BYTE*)&length;
	}
	else if (text && request->nPositionHigh == 0 && request->nPositionLow <= length)
	{
		response.cbRequested = MIN(request->cbRequested, (UINT32)length - request->nPositionLow);
		response.requestedData = (const BYTE*)text + request->nPositionLow;
	}
	SAY("read %s", text ? g_files[i].name : "?");
	return clip->ServerFileContentsResponse(clip, &response);
}

/* The app's files: say what they are, and ask for the first one. */
static UINT pasted_files(CliprdrServerContext* clip, const CLIPRDR_FORMAT_DATA_RESPONSE* response)
{
	FILEDESCRIPTORW* files = NULL;
	UINT32 count = 0;
	if (cliprdr_parse_file_list(response->requestedFormatData, response->common.dataLen, &files,
	                            &count) != CHANNEL_RC_OK)
		count = 0;
	for (UINT32 i = 0; i < count; i++)
	{
		printf("pasted file ");
		for (size_t c = 0; c < ARRAYSIZE(files[i].cFileName) && files[i].cFileName[c]; c++)
			printf("%c", (char)files[i].cFileName[c]);
		SAY(" %u", (unsigned)files[i].nFileSizeLow);
	}
	CLIPRDR_FILE_CONTENTS_REQUEST request = { 0 };
	request.common.msgType = CB_FILECONTENTS_REQUEST;
	request.streamId = 1;
	request.dwFlags = FILECONTENTS_RANGE;
	request.cbRequested = count > 0 ? files[0].nFileSizeLow : 0;
	free(files);
	if (count == 0)
		SAY("pasted no files");
	return count > 0 ? clip->ServerFileContentsRequest(clip, &request) : CHANNEL_RC_OK;
}

static UINT clip_contents_response(CliprdrServerContext* clip,
                                   const CLIPRDR_FILE_CONTENTS_RESPONSE* response)
{
	(void)clip;
	SAY("contents %.*s", (int)response->cbRequested, (const char*)response->requestedData);
	return CHANNEL_RC_OK;
}

static UINT clip_capabilities(CliprdrServerContext* clip, const CLIPRDR_CAPABILITIES* caps)
{
	(void)clip;
	(void)caps;
	return CHANNEL_RC_OK;
}

static UINT clip_format_list(CliprdrServerContext* clip, const CLIPRDR_FORMAT_LIST* list)
{
	Peer* peer = (Peer*)clip->custom;
	peer->app_files = 0;
	printf("offered");
	for (UINT32 i = 0; i < list->numFormats; i++)
	{
		const char* name = list->formats[i].formatName;
		if (name && strcmp(name, FILES_NAME) == 0)
			peer->app_files = list->formats[i].formatId;
		printf(" %s", list->formats[i].formatId == CF_UNICODETEXT ? "text"
		              : list->formats[i].formatId == CF_DIB       ? "dib"
		              : list->formats[i].formatName               ? list->formats[i].formatName
		                                                          : "?");
	}
	SAY("%s", "");
	CLIPRDR_FORMAT_LIST_RESPONSE response = { 0 };
	response.common.msgType = CB_FORMAT_LIST_RESPONSE;
	response.common.msgFlags = CB_RESPONSE_OK;
	return clip->ServerFormatListResponse(clip, &response);
}

static UINT clip_format_list_response(CliprdrServerContext* clip,
                                      const CLIPRDR_FORMAT_LIST_RESPONSE* response)
{
	(void)clip;
	(void)response;
	return CHANNEL_RC_OK;
}

static UINT clip_data_request(CliprdrServerContext* clip, const CLIPRDR_FORMAT_DATA_REQUEST* request)
{
	if (request->requestedFormatId == FILES_FORMAT)
		return send_file_list(clip);
	WCHAR text[ARRAYSIZE(g_text)] = { 0 };
	for (size_t i = 0; i < ARRAYSIZE(g_text); i++)
		text[i] = (WCHAR)g_text[i];
	CLIPRDR_FORMAT_DATA_RESPONSE response = { 0 };
	const BOOL ok = request->requestedFormatId == CF_UNICODETEXT;
	response.common.msgType = CB_FORMAT_DATA_RESPONSE;
	response.common.msgFlags = ok ? CB_RESPONSE_OK : CB_RESPONSE_FAIL;
	response.common.dataLen = ok ? sizeof(text) : 0;
	response.requestedFormatData = (BYTE*)text;
	return clip->ServerFormatDataResponse(clip, &response);
}

static UINT clip_data_response(CliprdrServerContext* clip,
                               const CLIPRDR_FORMAT_DATA_RESPONSE* response)
{
	if (((Peer*)clip->custom)->app_files)
		return pasted_files(clip, response);
	printf("pasted ");
	const BYTE* data = response->requestedFormatData;
	for (UINT32 i = 0; data && i + 1 < response->common.dataLen && (data[i] || data[i + 1]); i += 2)
		printf(data[i + 1] || data[i] < 32 || data[i] > 126 ? "\\u%04x" : "%c",
		       data[i] | (data[i + 1] << 8));
	SAY("%s", "");
	return CHANNEL_RC_OK;
}

static void clip_start(Peer* peer)
{
	CliprdrServerContext* clip = cliprdr_server_context_new(peer->vcm);
	if (!clip)
		return;
	clip->custom = peer;
	clip->rdpcontext = &peer->context;
	clip->useLongFormatNames = TRUE;
	clip->autoInitializationSequence = TRUE;
	clip->streamFileClipEnabled = TRUE;
	clip->fileClipNoFilePaths = TRUE;
	clip->hasHugeFileSupport = TRUE;
	clip->ClientFileContentsRequest = clip_contents_request;
	clip->ClientFileContentsResponse = clip_contents_response;
	clip->ClientCapabilities = clip_capabilities;
	clip->ClientFormatList = clip_format_list;
	clip->ClientFormatListResponse = clip_format_list_response;
	clip->ClientFormatDataRequest = clip_data_request;
	clip->ClientFormatDataResponse = clip_data_response;
	peer->clip = clip;
	if (clip->Start(clip) != CHANNEL_RC_OK)
		SAY("the clipboard didn't start");
}

static void clip_copy(Peer* peer, BOOL files)
{
	CLIPRDR_FORMAT format = { .formatId = files ? FILES_FORMAT : CF_UNICODETEXT,
		                      .formatName = files ? FILES_NAME : NULL };
	CLIPRDR_FORMAT_LIST list = { 0 };
	list.common.msgType = CB_FORMAT_LIST;
	list.numFormats = 1;
	list.formats = &format;
	if (peer->clip && peer->clip->ServerFormatList(peer->clip, &list) == CHANNEL_RC_OK)
		SAY("copied");
}

static void clip_paste(Peer* peer)
{
	CLIPRDR_FORMAT_DATA_REQUEST request = { 0 };
	request.common.msgType = CB_FORMAT_DATA_REQUEST;
	request.common.dataLen = 4;
	request.requestedFormatId = peer->app_files ? peer->app_files : CF_UNICODETEXT;
	if (peer->clip)
		(void)peer->clip->ServerFormatDataRequest(peer->clip, &request);
}

/* -- Input ------------------------------------------------------------------ */

static BOOL on_key(rdpInput* input, UINT16 flags, UINT8 code)
{
	Peer* peer = (Peer*)input->context;
	const BOOL down = !(flags & KBD_FLAGS_RELEASE);
	SAY("key %s %s%02x", down ? "down" : "up", flags & KBD_FLAGS_EXTENDED ? "e0" : "", code);
	if (code == 0x1D)
		peer->ctrl = down;
	else if (down && peer->ctrl && code == 0x2E)
		clip_copy(peer, FALSE);
	else if (down && peer->ctrl && code == 0x21)
		clip_copy(peer, TRUE);
	else if (down && peer->ctrl && code == 0x2F)
		clip_paste(peer);
	return TRUE;
}

static BOOL on_unicode(rdpInput* input, UINT16 flags, UINT16 code)
{
	(void)input;
	if (!(flags & KBD_FLAGS_RELEASE))
		SAY("character %04x", code);
	return TRUE;
}

static BOOL on_mouse(rdpInput* input, UINT16 flags, UINT16 x, UINT16 y)
{
	if (flags & (PTR_FLAGS_WHEEL | PTR_FLAGS_HWHEEL))
		SAY("wheel %04x", flags);
	else if (flags & (PTR_FLAGS_BUTTON1 | PTR_FLAGS_BUTTON2 | PTR_FLAGS_BUTTON3))
	{
		SAY("button %04x %u %u", flags, x, y);
		if ((flags & PTR_FLAGS_DOWN) && !mark(input->context, x, y))
			return FALSE;
	}
	return TRUE;
}

static BOOL on_mouse_ext(rdpInput* input, UINT16 flags, UINT16 x, UINT16 y)
{
	(void)input;
	SAY("button ext %04x %u %u", flags, x, y);
	return TRUE;
}

static BOOL on_locks(rdpInput* input, UINT32 flags)
{
	(void)input;
	SAY("locks %x", flags);
	return TRUE;
}

/* -- Displays --------------------------------------------------------------- */

static UINT on_layout(DispServerContext* disp, const DISPLAY_CONTROL_MONITOR_LAYOUT_PDU* pdu)
{
	Peer* peer = (Peer*)disp->custom;
	const UINT32 count = MIN(pdu->NumMonitors, ARRAYSIZE(peer->next));
	INT32 left = 0, top = 0;
	printf("layout");
	for (UINT32 i = 0; i < count; i++)
	{
		const DISPLAY_CONTROL_MONITOR_LAYOUT* m = &pdu->Monitors[i];
		left = MIN(left, m->Left);
		top = MIN(top, m->Top);
		printf(" %ux%u%+d%+d@%u%s", m->Width, m->Height, m->Left, m->Top, m->DesktopScaleFactor,
		       m->Flags & DISPLAY_CONTROL_MONITOR_PRIMARY ? "*" : "");
	}
	SAY("%s", "");
	EnterCriticalSection(&peer->lock);
	for (UINT32 i = 0; i < count; i++)
	{
		const DISPLAY_CONTROL_MONITOR_LAYOUT* m = &pdu->Monitors[i];
		peer->next[i].left = (UINT16)(m->Left - left);
		peer->next[i].top = (UINT16)(m->Top - top);
		peer->next[i].right = (UINT16)(m->Left - left + (INT32)m->Width);
		peer->next[i].bottom = (UINT16)(m->Top - top + (INT32)m->Height);
	}
	peer->next_count = count;
	LeaveCriticalSection(&peer->lock);
	(void)SetEvent(peer->laid_out);
	return CHANNEL_RC_OK;
}

static BOOL disp_start(Peer* peer)
{
	peer->disp_open = TRUE;
	peer->disp = disp_server_context_new(peer->vcm);
	if (!peer->disp)
		return FALSE;
	peer->disp->custom = peer;
	peer->disp->rdpcontext = &peer->context;
	peer->disp->MaxNumMonitors = ARRAYSIZE(peer->next);
	peer->disp->MaxMonitorAreaFactorA = 8192;
	peer->disp->MaxMonitorAreaFactorB = 8192;
	peer->disp->DispMonitorLayout = on_layout;
	return peer->disp->Open(peer->disp) == CHANNEL_RC_OK &&
	       peer->disp->DisplayControlCaps(peer->disp) == CHANNEL_RC_OK;
}

/* Gives the desktop the size of the layout that came. */
static BOOL follow_layout(Peer* peer)
{
	rdpSettings* s = peer->context.settings;
	UINT32 w = 0, h = 0;
	(void)ResetEvent(peer->laid_out);
	EnterCriticalSection(&peer->lock);
	memcpy(peer->displays, peer->next, sizeof(peer->displays));
	peer->display_count = peer->next_count;
	LeaveCriticalSection(&peer->lock);
	for (UINT32 i = 0; i < peer->display_count; i++)
	{
		w = MAX(w, peer->displays[i].right);
		h = MAX(h, peer->displays[i].bottom);
	}
	if (w == freerdp_settings_get_uint32(s, FreeRDP_DesktopWidth) &&
	    h == freerdp_settings_get_uint32(s, FreeRDP_DesktopHeight))
		return draw(&peer->context);
	/* It's drawn once the app is active again. */
	return freerdp_settings_set_uint32(s, FreeRDP_DesktopWidth, w) &&
	       freerdp_settings_set_uint32(s, FreeRDP_DesktopHeight, h) &&
	       peer->context.update->DesktopResize(&peer->context);
}

/* -- Connection ------------------------------------------------------------- */

static BOOL context_new(freerdp_peer* client, rdpContext* context)
{
	(void)client;
	Peer* peer = (Peer*)context;
	InitializeCriticalSection(&peer->lock);
	peer->laid_out = CreateEvent(NULL, TRUE, FALSE, NULL);
	peer->vcm = WTSOpenServerA((LPSTR)context);
	return peer->laid_out && peer->vcm && peer->vcm != INVALID_HANDLE_VALUE;
}

static void context_free(freerdp_peer* client, rdpContext* context)
{
	(void)client;
	Peer* peer = (Peer*)context;
	if (peer->clip)
	{
		(void)peer->clip->Stop(peer->clip);
		cliprdr_server_context_free(peer->clip);
	}
	if (peer->disp)
	{
		(void)peer->disp->Close(peer->disp);
		disp_server_context_free(peer->disp);
	}
	WTSCloseServer(peer->vcm);
	(void)CloseHandle(peer->laid_out);
	DeleteCriticalSection(&peer->lock);
}

static BOOL post_connect(freerdp_peer* client)
{
	const rdpSettings* s = client->context->settings;
	Peer* peer = (Peer*)client->context;
	const char* user = freerdp_settings_get_string(s, FreeRDP_Username);
	const char* domain = freerdp_settings_get_string(s, FreeRDP_Domain);
	const char* password = freerdp_settings_get_string(s, FreeRDP_Password);
	/* Only tests connect here, but still: no passwords in a log. */
	SAY("connected %ux%u scale %u user \"%s\" domain \"%s\" password %s",
	    freerdp_settings_get_uint32(s, FreeRDP_DesktopWidth),
	    freerdp_settings_get_uint32(s, FreeRDP_DesktopHeight),
	    freerdp_settings_get_uint32(s, FreeRDP_DesktopScaleFactor), user ? user : "",
	    domain ? domain : "",
	    password && strcmp(password, "secret") == 0 ? "right" : "wrong");
	/* The displays it started with. */
	const UINT32 count =
	    MIN(freerdp_settings_get_uint32(s, FreeRDP_MonitorCount), ARRAYSIZE(peer->displays));
	INT32 left = 0, top = 0;
	for (int pass = 0; count > 1 && pass < 2; pass++)
	{
		for (UINT32 i = 0; i < count; i++)
		{
			const rdpMonitor* m =
			    freerdp_settings_get_pointer_array(s, FreeRDP_MonitorDefArray, i);
			if (pass == 0)
			{
				left = MIN(left, m->x);
				top = MIN(top, m->y);
				printf("%s%dx%d%+d%+d@%u%s", i ? " " : "started on ", m->width, m->height, m->x,
				       m->y, m->attributes.desktopScaleFactor, m->is_primary ? "*" : "");
				continue;
			}
			peer->displays[i].left = (UINT16)(m->x - left);
			peer->displays[i].top = (UINT16)(m->y - top);
			peer->displays[i].right = (UINT16)(m->x - left + m->width);
			peer->displays[i].bottom = (UINT16)(m->y - top + m->height);
		}
		if (pass == 0)
			SAY("%s", "");
	}
	peer->display_count = count > 1 ? count : 1;
	if (count <= 1)
	{
		peer->displays[0].right = (UINT16)freerdp_settings_get_uint32(s, FreeRDP_DesktopWidth);
		peer->displays[0].bottom = (UINT16)freerdp_settings_get_uint32(s, FreeRDP_DesktopHeight);
	}
	return TRUE;
}

static BOOL activate(freerdp_peer* client)
{
	Peer* peer = (Peer*)client->context;
	if (!peer->active && WTSVirtualChannelManagerIsChannelJoined(peer->vcm, CLIPRDR_SVC_CHANNEL_NAME))
		clip_start(peer);
	peer->active = TRUE;
	return draw(client->context);
}

static BOOL set_up(freerdp_peer* client)
{
	client->ContextSize = sizeof(Peer);
	client->ContextNew = context_new;
	client->ContextFree = context_free;
	if (!freerdp_peer_context_new(client))
		return FALSE;
	rdpSettings* s = client->context->settings;
	rdpPrivateKey* key = freerdp_key_new_from_file_enc(g_key, NULL);
	rdpCertificate* cert = freerdp_certificate_new_from_file(g_cert);
	if (!key || !cert || !freerdp_settings_set_pointer_len(s, FreeRDP_RdpServerRsaKey, key, 1) ||
	    !freerdp_settings_set_pointer_len(s, FreeRDP_RdpServerCertificate, cert, 1))
		return FALSE;
	if (!freerdp_settings_set_bool(s, FreeRDP_RdpSecurity, FALSE) ||
	    !freerdp_settings_set_bool(s, FreeRDP_TlsSecurity, TRUE) ||
	    !freerdp_settings_set_bool(s, FreeRDP_NlaSecurity, FALSE) ||
	    !freerdp_settings_set_bool(s, FreeRDP_ExtSecurity, FALSE) ||
	    !freerdp_settings_set_uint32(s, FreeRDP_ColorDepth, 32) ||
	    !freerdp_settings_set_bool(s, FreeRDP_SupportDynamicChannels, TRUE) ||
	    !freerdp_settings_set_uint32(s, FreeRDP_MultifragMaxRequestSize, 0xFFFFFF))
		return FALSE;
	client->PostConnect = post_connect;
	client->Activate = activate;
	rdpInput* input = client->context->input;
	input->SynchronizeEvent = on_locks;
	input->KeyboardEvent = on_key;
	input->UnicodeKeyboardEvent = on_unicode;
	input->MouseEvent = on_mouse;
	input->ExtendedMouseEvent = on_mouse_ext;
	return client->Initialize(client);
}

static DWORD WINAPI serve(LPVOID arg)
{
	freerdp_peer* client = arg;
	if (set_up(client))
	{
		Peer* peer = (Peer*)client->context;
		while (TRUE)
		{
			HANDLE handles[MAXIMUM_WAIT_OBJECTS] = { 0 };
			DWORD count = client->GetEventHandles(client, handles, 32);
			if (count == 0)
				break;
			handles[count++] = WTSVirtualChannelManagerGetEventHandle(peer->vcm);
			handles[count++] = peer->laid_out;
			if (WaitForMultipleObjects(count, handles, FALSE, INFINITE) == WAIT_FAILED ||
			    !client->CheckFileDescriptor(client) ||
			    /* Too early, and it never gets dynamic channels. */
			    !WTSVirtualChannelManagerCheckFileDescriptorEx(peer->vcm, peer->active))
				break;
			if (peer->active && !peer->disp_open &&
			    WTSVirtualChannelManagerIsChannelJoined(peer->vcm, DRDYNVC_SVC_CHANNEL_NAME) &&
			    WTSVirtualChannelManagerGetDrdynvcState(peer->vcm) == DRDYNVC_STATE_READY &&
			    !disp_start(peer))
				SAY("display control didn't start");
			if (peer->active && WaitForSingleObject(peer->laid_out, 0) == WAIT_OBJECT_0 &&
			    !follow_layout(peer))
				break;
		}
		SAY("disconnected");
		client->Disconnect(client);
	}
	freerdp_peer_context_free(client);
	freerdp_peer_free(client);
	return 0;
}

static BOOL accepted(freerdp_listener* listener, freerdp_peer* client)
{
	(void)listener;
	HANDLE thread = CreateThread(NULL, 0, serve, client, 0, NULL);
	if (!thread)
		return FALSE;
	(void)CloseHandle(thread);
	return TRUE;
}

int main(int argc, char** argv)
{
	if (argc != 4)
	{
		(void)fprintf(stderr, "usage: test-server PORT CERTIFICATE KEY\n");
		return 2;
	}
	g_cert = argv[2];
	g_key = argv[3];
	WSADATA data;
	if (!WTSRegisterWtsApiFunctionTable(FreeRDP_InitWtsApi()) ||
	    !winpr_InitializeSSL(WINPR_SSL_INIT_DEFAULT) || WSAStartup(MAKEWORD(2, 2), &data) != 0)
		return 1;
	freerdp_listener* listener = freerdp_listener_new();
	if (!listener)
		return 1;
	listener->PeerAccepted = accepted;
	if (!listener->Open(listener, "127.0.0.1", (UINT16)atoi(argv[1])))
		return 1;
	SAY("ready");
	while (TRUE)
	{
		HANDLE handles[32] = { 0 };
		const DWORD count = listener->GetEventHandles(listener, handles, 32);
		if (count == 0 || WaitForMultipleObjects(count, handles, FALSE, INFINITE) == WAIT_FAILED ||
		    !listener->CheckFileDescriptor(listener))
			return 1;
	}
}
