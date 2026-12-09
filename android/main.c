// rawdrawandroid + Camera2 POC.
//
// Draws the camera status, a colour viewfinder, and touch buttons for camera
// selection and pro-style controls. Camera ownership lives in camera_poc.c;
// this file only handles permission, lifecycle, input, and UI.

#include <android/log.h>
#include <android_native_app_glue.h>
#include <GLES3/gl3.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#include "CNFGAndroid.h"
#define CNFG_IMPLEMENTATION
#include "CNFG.h"

#include "app_permission.h"
#include "camera_poc.h"

#define LOG_TAG "AndroidCam"
#define LOGI(...) __android_log_print(ANDROID_LOG_INFO, LOG_TAG, __VA_ARGS__)

#define PERMISSION_CHECK_FRAMES 30
#define BUTTON_MAX 32
#define BUTTON_HEIGHT 64
#define ROW_HEIGHT 96
#define CONTROLS_Y 260

typedef enum {
	ACTION_NONE = 0,
	ACTION_CAMERA_PREVIOUS,
	ACTION_CAMERA_NEXT,
	ACTION_FOCUS_CYCLE,
	ACTION_FOCUS_DECREASE,
	ACTION_FOCUS_INCREASE,
	ACTION_AE_TOGGLE,
	ACTION_EV_DECREASE,
	ACTION_EV_INCREASE,
	ACTION_ISO_DECREASE,
	ACTION_ISO_INCREASE,
	ACTION_SHUTTER_DECREASE,
	ACTION_SHUTTER_INCREASE,
	ACTION_WB_PREVIOUS,
	ACTION_WB_NEXT,
} UiAction;

typedef struct {
	short x0;
	short y0;
	short x1;
	short y1;
	int action;
} UiButton;

static UiButton g_buttons[BUTTON_MAX];
static int g_button_count;
static unsigned int g_viewfinder_texture;
static volatile int g_suspended;
static volatile int g_quit;
static int g_permission_granted;
static int g_permission_requested;
static int g_permission_check_counter;

void HandleResume(void)
{
	LOGI("activity resume");
	g_suspended = 0;
	g_permission_requested = 0;
}

void HandleSuspend(void)
{
	LOGI("activity suspend");
	g_suspended = 1;
	camera_poc_stop();
	// The EGL context is destroyed on suspend; the texture name is stale.
	g_viewfinder_texture = 0;
}

static void on_window_termination(void)
{
	LOGI("window termination");
	g_quit = 1;
	camera_poc_stop();
}

// rawdraw's Android driver requires these app callbacks at link time.
void HandleKey(int keycode, int bDown)
{
	(void)keycode;
	(void)bDown;
}

void HandleMotion(int x, int y, int mask)
{
	(void)x;
	(void)y;
	(void)mask;
}

int HandleDestroy(void)
{
	return 0;
}

static void dispatch_action(int action)
{
	switch (action) {
	case ACTION_CAMERA_PREVIOUS:
		camera_poc_select_previous();
		break;
	case ACTION_CAMERA_NEXT:
		camera_poc_select_next();
		break;
	case ACTION_FOCUS_CYCLE:
		camera_poc_cycle_focus_mode();
		break;
	case ACTION_FOCUS_DECREASE:
		camera_poc_adjust_focus(-1);
		break;
	case ACTION_FOCUS_INCREASE:
		camera_poc_adjust_focus(1);
		break;
	case ACTION_AE_TOGGLE:
		camera_poc_toggle_ae();
		break;
	case ACTION_EV_DECREASE:
		camera_poc_adjust_ev(-1);
		break;
	case ACTION_EV_INCREASE:
		camera_poc_adjust_ev(1);
		break;
	case ACTION_ISO_DECREASE:
		camera_poc_adjust_iso(-1);
		break;
	case ACTION_ISO_INCREASE:
		camera_poc_adjust_iso(1);
		break;
	case ACTION_SHUTTER_DECREASE:
		camera_poc_adjust_shutter(-1);
		break;
	case ACTION_SHUTTER_INCREASE:
		camera_poc_adjust_shutter(1);
		break;
	case ACTION_WB_PREVIOUS:
		camera_poc_cycle_wb(-1);
		break;
	case ACTION_WB_NEXT:
		camera_poc_cycle_wb(1);
		break;
	default:
		break;
	}
}

void HandleButton(int x, int y, int button, int bDown)
{
	(void)button;
	if (!bDown) {
		return;
	}
	for (int i = 0; i < g_button_count; i++) {
		const UiButton *candidate = &g_buttons[i];
		if (x >= candidate->x0 && x <= candidate->x1
				&& y >= candidate->y0 && y <= candidate->y1) {
			LOGI("button action %d at %d,%d", candidate->action, x, y);
			dispatch_action(candidate->action);
			return;
		}
	}
}

static void poll_permission(void)
{
	if (g_permission_granted) {
		return;
	}
	if (++g_permission_check_counter < PERMISSION_CHECK_FRAMES) {
		return;
	}
	g_permission_check_counter = 0;
	if (app_has_camera_permission()) {
		g_permission_granted = 1;
		LOGI("camera permission granted");
		return;
	}
	if (!g_permission_requested) {
		app_request_camera_permission();
		g_permission_requested = 1;
	}
}

static void draw_text_at(int x, int y, int scale, const char *text)
{
	CNFGPenX = x;
	CNFGPenY = y;
	CNFGDrawText(text, (short)scale);
}

static void draw_line(const char *text, int scale, int *y)
{
	draw_text_at(16, *y, scale, text);
	*y += 8 * scale;
}

static void add_button(int x, int y, int width, int height,
		const char *label, int action, int enabled)
{
	if (g_button_count < BUTTON_MAX) {
		UiButton *entry = &g_buttons[g_button_count++];
		entry->x0 = (short)x;
		entry->y0 = (short)y;
		entry->x1 = (short)(x + width);
		entry->y1 = (short)(y + height);
		entry->action = enabled ? action : ACTION_NONE;
	}
	CNFGColor(enabled ? 0x303030FF : 0x202020FF);
	CNFGTackRectangle((short)x, (short)y, (short)(x + width), (short)(y + height));
	CNFGColor(enabled ? 0xFFFFFFFF : 0x707070FF);
	draw_text_at(x + 10, y + (height - 6 * 4) / 2, 4, label);
}

static void draw_preview(const CameraPocStatus *status, int screen_width, int screen_height)
{
	int region_x = 0;
	int region_y = CONTROLS_Y + 6 * ROW_HEIGHT + 12;
	int region_width = screen_width;
	int region_height = screen_height - region_y;
	if (region_height < 32 || region_width < 32) {
		return;
	}
	int draw_width = region_width;
	int draw_height = draw_width * CAMERA_PREVIEW_HEIGHT / CAMERA_PREVIEW_WIDTH;
	if (draw_height > region_height) {
		draw_height = region_height;
		draw_width = draw_height * CAMERA_PREVIEW_WIDTH / CAMERA_PREVIEW_HEIGHT;
	}
	int draw_x = region_x + (region_width - draw_width) / 2;
	int draw_y = region_y + (region_height - draw_height) / 2;
	if (status->frames_total == 0) {
		CNFGColor(0xFFFFFFFF);
		draw_text_at(draw_x + 16, draw_y + 16, 4, "waiting for frames");
		return;
	}
	if (g_viewfinder_texture == 0) {
		g_viewfinder_texture = CNFGTexImage(
			(uint32_t *)status->preview, CAMERA_PREVIEW_WIDTH, CAMERA_PREVIEW_HEIGHT);
		glBindTexture(GL_TEXTURE_2D, g_viewfinder_texture);
		glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
		glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
	} else {
		glBindTexture(GL_TEXTURE_2D, g_viewfinder_texture);
		glTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0,
			CAMERA_PREVIEW_WIDTH, CAMERA_PREVIEW_HEIGHT,
			GL_RGBA, GL_UNSIGNED_BYTE, status->preview);
	}
	CNFGBlitTex(g_viewfinder_texture, draw_x, draw_y, draw_width, draw_height);
}

static void draw_camera_row(const CameraPocStatus *status, int y)
{
	char value[128];
	draw_text_at(24, y + 18, 5, "Camera");
	add_button(260, y, 70, BUTTON_HEIGHT, "<", ACTION_CAMERA_PREVIOUS, status->camera_count > 1);
	add_button(620, y, 70, BUTTON_HEIGHT, ">", ACTION_CAMERA_NEXT, status->camera_count > 1);
	snprintf(value, sizeof(value), "%s  %s  %d/%d", status->camera_id,
		status->camera_facing, status->camera_index + 1, status->camera_count);
	draw_text_at(350, y + 18, 4, value);
}

static void draw_focus_row(const CameraPocStatus *status, int y)
{
	char value[128];
	draw_text_at(24, y + 18, 5, "Focus");
	add_button(260, y, 260, BUTTON_HEIGHT, status->focus_mode, ACTION_FOCUS_CYCLE, true);
	add_button(540, y, 70, BUTTON_HEIGHT, "-", ACTION_FOCUS_DECREASE,
		status->focus_supported);
	add_button(620, y, 70, BUTTON_HEIGHT, "+", ACTION_FOCUS_INCREASE,
		status->focus_supported);
	if (status->focus_supported) {
		snprintf(value, sizeof(value), "%.2f / %.2f diopter",
			status->focus_distance, status->focus_distance_max);
	} else {
		snprintf(value, sizeof(value), "manual focus n/a");
	}
	draw_text_at(720, y + 18, 4, value);
}

static void draw_exposure_row(const CameraPocStatus *status, int y)
{
	char value[64];
	draw_text_at(24, y + 18, 5, "Exposure");
	add_button(260, y, 200, BUTTON_HEIGHT, status->ae_manual ? "manual" : "auto",
		ACTION_AE_TOGGLE, status->manual_exposure_supported);
	add_button(480, y, 70, BUTTON_HEIGHT, "-", ACTION_EV_DECREASE, !status->ae_manual);
	add_button(700, y, 70, BUTTON_HEIGHT, "+", ACTION_EV_INCREASE, !status->ae_manual);
	snprintf(value, sizeof(value), "%.1f EV", (double)((float)status->ev * status->ev_step));
	draw_text_at(570, y + 18, 4, value);
}

static void draw_iso_row(const CameraPocStatus *status, int y)
{
	char value[64];
	draw_text_at(24, y + 18, 5, "ISO");
	add_button(260, y, 70, BUTTON_HEIGHT, "-", ACTION_ISO_DECREASE,
		status->manual_exposure_supported);
	add_button(500, y, 70, BUTTON_HEIGHT, "+", ACTION_ISO_INCREASE,
		status->manual_exposure_supported);
	snprintf(value, sizeof(value), "%d", status->iso);
	draw_text_at(350, y + 18, 4, value);
}

static void draw_shutter_row(const CameraPocStatus *status, int y)
{
	char value[64];
	double milliseconds = (double)status->exposure_ns / 1000000.0;
	draw_text_at(24, y + 18, 5, "Shutter");
	add_button(260, y, 70, BUTTON_HEIGHT, "-", ACTION_SHUTTER_DECREASE,
		status->manual_exposure_supported);
	add_button(500, y, 70, BUTTON_HEIGHT, "+", ACTION_SHUTTER_INCREASE,
		status->manual_exposure_supported);
	snprintf(value, sizeof(value), "%.2f ms", milliseconds);
	draw_text_at(350, y + 18, 4, value);
}

static void draw_wb_row(const CameraPocStatus *status, int y)
{
	draw_text_at(24, y + 18, 5, "White balance");
	add_button(260, y, 70, BUTTON_HEIGHT, "<", ACTION_WB_PREVIOUS, true);
	add_button(700, y, 70, BUTTON_HEIGHT, ">", ACTION_WB_NEXT, true);
	draw_text_at(350, y + 18, 4, status->wb_mode);
}

static void draw_screen(void)
{
	short screen_width = 0;
	short screen_height = 0;
	char line[192];
	const CameraPocStatus *status = camera_poc_status();
	g_button_count = 0;
	CNFGClearFrame();
	CNFGGetDimensions(&screen_width, &screen_height);
	// Draw the viewfinder first so the controls and status text sit on top.
	draw_preview(status, screen_width, screen_height);

	CNFGColor(0xFFFFFFFF);
	int y = 20;
	draw_line("Camera2 / rawdrawandroid POC", 6, &y);
	y += 10;
	CNFGColor(0x80FF80FF);
	snprintf(line, sizeof(line), "API %d   camera %s   %s", android_sdk_version,
		status->camera_id, status->camera_facing);
	draw_line(line, 4, &y);
	if (g_permission_granted) {
		snprintf(line, sizeof(line), "camera permission: granted");
	} else if (g_permission_requested) {
		snprintf(line, sizeof(line), "camera permission: requested (waiting)");
	} else {
		snprintf(line, sizeof(line), "camera permission: pending");
	}
	draw_line(line, 4, &y);
	CNFGColor(0xFFFFFFFF);
	snprintf(line, sizeof(line), "%dx%d   %u fps   %u frames",
		status->width, status->height, status->fps, status->frames_total);
	draw_line(line, 4, &y);
	if (status->error[0] != '\0') {
		CNFGColor(0xFF6060FF);
		snprintf(line, sizeof(line), "error: %s", status->error);
		draw_line(line, 4, &y);
	}

	int row = CONTROLS_Y;
	draw_camera_row(status, row);
	row += ROW_HEIGHT;
	draw_focus_row(status, row);
	row += ROW_HEIGHT;
	draw_exposure_row(status, row);
	row += ROW_HEIGHT;
	draw_iso_row(status, row);
	row += ROW_HEIGHT;
	draw_shutter_row(status, row);
	row += ROW_HEIGHT;
	draw_wb_row(status, row);

	CNFGSwapBuffers();
}

int main(int argc, char **argv)
{
	(void)argc;
	(void)argv;
	// rawdraw colors are 0xRRGGBBAA.
	CNFGBGColor = 0x101010FF;
	CNFGSetupFullscreen("Android Camera POC", 0);
	HandleWindowTermination = on_window_termination;
	LOGI("rawdraw Camera2 POC started");

	while (!g_quit) {
		CNFGHandleInput();
		if (g_suspended) {
			usleep(50000);
			continue;
		}
		poll_permission();
		if (g_permission_granted) {
			if (camera_poc_status()->state == CAMERA_POC_IDLE) {
				camera_poc_start();
			}
			camera_poc_poll();
		}
		draw_screen();
	}
	LOGI("main loop exit, quit=%d", g_quit);
	camera_poc_shutdown();
	return 0;
}
