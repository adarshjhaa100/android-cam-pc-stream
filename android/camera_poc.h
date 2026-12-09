#ifndef CAMERA_POC_H
#define CAMERA_POC_H

#include <stdbool.h>
#include <stdint.h>

#define CAMERA_PREVIEW_WIDTH 720
#define CAMERA_PREVIEW_HEIGHT 960
#define CAMERA_ID_MAX 64
#define CAMERA_ERROR_MAX 160
#define CAMERA_FACING_MAX 16
#define CAMERA_MODE_NAME_MAX 32

typedef enum {
	CAMERA_POC_IDLE = 0,
	CAMERA_POC_OPENING,
	CAMERA_POC_STREAMING,
	CAMERA_POC_ERROR,
} CameraPocState;

typedef struct {
	CameraPocState state;
	char camera_id[CAMERA_ID_MAX];
	char error[CAMERA_ERROR_MAX];
	int32_t width;
	int32_t height;
	uint32_t frames_total;
	uint32_t fps;
	uint64_t last_timestamp_ns;
	uint32_t preview[CAMERA_PREVIEW_WIDTH * CAMERA_PREVIEW_HEIGHT];

	int32_t camera_count;
	int32_t camera_index;
	char camera_facing[CAMERA_FACING_MAX];

	char focus_mode[CAMERA_MODE_NAME_MAX];
	bool focus_manual;
	bool focus_supported;
	float focus_distance;
	float focus_distance_max;

	bool ae_manual;
	bool manual_exposure_supported;
	int32_t ev;
	int32_t ev_min;
	int32_t ev_max;
	float ev_step;
	int32_t iso;
	int32_t iso_min;
	int32_t iso_max;
	int64_t exposure_ns;
	int64_t exposure_min_ns;
	int64_t exposure_max_ns;

	char wb_mode[CAMERA_MODE_NAME_MAX];
} CameraPocStatus;

void camera_poc_start(void);
void camera_poc_stop(void);
void camera_poc_shutdown(void);
void camera_poc_poll(void);
const CameraPocStatus *camera_poc_status(void);

void camera_poc_select_next(void);
void camera_poc_select_previous(void);
void camera_poc_cycle_focus_mode(void);
void camera_poc_adjust_focus(int direction);
void camera_poc_toggle_ae(void);
void camera_poc_adjust_ev(int direction);
void camera_poc_adjust_iso(int direction);
void camera_poc_adjust_shutter(int direction);
void camera_poc_cycle_wb(int direction);

#endif
