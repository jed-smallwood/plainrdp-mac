/* A pretend computer to test the app with: it draws a picture, says on stdout
 * what it's told, and copies and pastes text. It listens on this computer only,
 * and takes any user name. It isn't part of the app.
 *
 *   test-server PORT CERTIFICATE KEY
 *
 * Ctrl+C copies "Hello from the computer" and Ctrl+V pastes. Clicks leave a mark. */

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <freerdp/channels/channels.h>
#include <freerdp/channels/cliprdr.h>
#include <freerdp/channels/wtsvc.h>
#include <freerdp/codec/color.h>
#include <freerdp/freerdp.h>
#include <freerdp/listener.h>
#include <freerdp/server/cliprdr.h>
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
	const UINT32 w = freerdp_settings_get_uint32(context->settings, FreeRDP_DesktopWidth);
	const UINT32 h = freerdp_settings_get_uint32(context->settings, FreeRDP_DesktopHeight);
	BYTE tile[TILE * TILE * 4];
	for (UINT32 top = 0; top < h; top += TILE)
	{
		for (UINT32 left = 0; left < w; left += TILE)
		{
			const UINT32 tw = MIN(TILE, w - left), th = MIN(TILE, h - top);
			/* Raw pictures go from the bottom up. */
			for (UINT32 y = 0; y < th; y++)
				for (UINT32 x = 0; x < tw; x++)
					pixel(&tile[((th - 1 - y) * tw + x) * 4], left + x, top + y, w, h);
			if (!send_area(context, left, top, tw, th, tile))
				return FALSE;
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

static UINT clip_capabilities(CliprdrServerContext* clip, const CLIPRDR_CAPABILITIES* caps)
{
	(void)clip;
	(void)caps;
	return CHANNEL_RC_OK;
}

static UINT clip_format_list(CliprdrServerContext* clip, const CLIPRDR_FORMAT_LIST* list)
{
	printf("offered");
	for (UINT32 i = 0; i < list->numFormats; i++)
		printf(" %s", list->formats[i].formatId == CF_UNICODETEXT ? "text"
		              : list->formats[i].formatId == CF_DIB       ? "dib"
		              : list->formats[i].formatName               ? list->formats[i].formatName
		                                                          : "?");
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
	(void)clip;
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
	clip->ClientCapabilities = clip_capabilities;
	clip->ClientFormatList = clip_format_list;
	clip->ClientFormatListResponse = clip_format_list_response;
	clip->ClientFormatDataRequest = clip_data_request;
	clip->ClientFormatDataResponse = clip_data_response;
	peer->clip = clip;
	if (clip->Start(clip) != CHANNEL_RC_OK)
		SAY("the clipboard didn't start");
}

static void clip_copy(Peer* peer)
{
	CLIPRDR_FORMAT format = { .formatId = CF_UNICODETEXT };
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
	request.requestedFormatId = CF_UNICODETEXT;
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
		clip_copy(peer);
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

/* -- Connection ------------------------------------------------------------- */

static BOOL context_new(freerdp_peer* client, rdpContext* context)
{
	(void)client;
	Peer* peer = (Peer*)context;
	peer->vcm = WTSOpenServerA((LPSTR)context);
	return peer->vcm && peer->vcm != INVALID_HANDLE_VALUE;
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
	WTSCloseServer(peer->vcm);
}

static BOOL post_connect(freerdp_peer* client)
{
	const rdpSettings* s = client->context->settings;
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
			if (WaitForMultipleObjects(count, handles, FALSE, INFINITE) == WAIT_FAILED ||
			    !client->CheckFileDescriptor(client) ||
			    !WTSVirtualChannelManagerCheckFileDescriptor(peer->vcm))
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
