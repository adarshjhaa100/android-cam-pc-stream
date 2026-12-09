// Camera2 NDK proof of concept for rawdrawandroid.
//
// Opens a camera, streams YUV_420_888 frames into an AImageReader, publishes
// a colour viewfinder and status snapshot, and applies focus/exposure/WB
// controls to the repeating request. All camera objects are owned here and
// torn down in release_handles.

#include "camera_poc.h"

#include <android/log.h>
#include <android/native_window.h>
#include <camera/NdkCameraCaptureSession.h>
#include <camera/NdkCameraDevice.h>
#include <camera/NdkCameraManager.h>
#include <camera/NdkCameraMetadata.h>
#include <camera/NdkCaptureRequest.h>
#include <media/NdkImage.h>
#include <media/NdkImageReader.h>
#include <stdatomic.h>
#include <stdio.h>
#include <string.h>
#include <time.h>

#define LOG_TAG "AndroidCam"
#define LOGI(...) __android_log_print(ANDROID_LOG_INFO, LOG_TAG, __VA_ARGS__)
#define LOGE(...) __android_log_print(ANDROID_LOG_ERROR, LOG_TAG, __VA_ARGS__)

#define FRAME_QUEUE_MAX 4
#define CAMERA_COUNT_MAX 8
#define MODE_COUNT_MAX 12
#define STREAM_WIDTH_MAX 3840
#define STREAM_HEIGHT_MAX 2160
#define FPS_WINDOW_NS 1000000000ULL
#define PREVIEW_PIXELS (CAMERA_PREVIEW_WIDTH * CAMERA_PREVIEW_HEIGHT)
#define PREVIEW_BYTES (PREVIEW_PIXELS * 4)

// Always-on invariant check: a violated invariant is a programmer error.
#define CAM_ASSERT(condition) do { \
	if (!(condition)) { \
		__android_log_assert(#condition, LOG_TAG, \
			"camera assertion failed at %s:%d", __FILE__, __LINE__); \
	} \
} while (0)

_Static_assert(CAMERA_PREVIEW_WIDTH > 0, "preview width must be positive");
_Static_assert(CAMERA_PREVIEW_HEIGHT > 0, "preview height must be positive");
_Static_assert(PREVIEW_BYTES == sizeof(((CameraPocStatus *)0)->preview),
	"preview buffer size must match the status struct");
_Static_assert(CAMERA_COUNT_MAX > 0, "camera table must be non-empty");
_Static_assert(MODE_COUNT_MAX > 0, "mode table must be non-empty");

typedef struct {
	char id[CAMERA_ID_MAX];
	uint8_t facing;
} CameraEntry;

typedef struct {
	CameraEntry cameras[CAMERA_COUNT_MAX];
	int camera_count;
	int camera_index;

	uint8_t af_modes[MODE_COUNT_MAX];
	size_t af_mode_count;
	size_t af_mode_index;
	uint8_t awb_modes[MODE_COUNT_MAX];
	size_t awb_mode_count;
	size_t awb_mode_index;

	float focus_distance_max;
	float focus_distance;
	int32_t ev_min;
	int32_t ev_max;
	float ev_step;
	int32_t ev;
	bool ae_manual;
	int32_t iso_min;
	int32_t iso_max;
	int32_t iso;
	int64_t exposure_min_ns;
	int64_t exposure_max_ns;
	int64_t exposure_ns;
	int32_t sensor_orientation;
} CameraControls;

typedef struct {
	ACameraManager *manager;
	ACameraDevice *device;
	ACameraCaptureSession *session;
	ACaptureRequest *request;
	ACameraOutputTarget *target;
	ACaptureSessionOutput *session_output;
	ACaptureSessionOutputContainer *outputs;
	AImageReader *reader;
	ANativeWindow *reader_window;
	bool repeating;
	uint32_t window_frames;
	uint64_t window_start_ns;
	CameraControls controls;
	CameraPocStatus status;
} CameraPoc;

static CameraPoc g_camera;

// Written by Camera2 callback threads, consumed on the UI thread.
static _Atomic int g_device_error;
static _Atomic int g_device_disconnected;

static uint64_t monotonic_ns(void)
{
	struct timespec now;
	clock_gettime(CLOCK_MONOTONIC, &now);
	return (uint64_t)now.tv_sec * FPS_WINDOW_NS + (uint64_t)now.tv_nsec;
}

static int32_t clamp_i32(int32_t value, int32_t low, int32_t high)
{
	if (value < low) {
		return low;
	}
	if (value > high) {
		return high;
	}
	return value;
}

static int64_t clamp_i64(int64_t value, int64_t low, int64_t high)
{
	if (value < low) {
		return low;
	}
	if (value > high) {
		return high;
	}
	return value;
}

static float clamp_f32(float value, float low, float high)
{
	if (value < low) {
		return low;
	}
	if (value > high) {
		return high;
	}
	return value;
}

static void set_error(const char *text)
{
	snprintf(g_camera.status.error, sizeof(g_camera.status.error), "%s", text);
	g_camera.status.state = CAMERA_POC_ERROR;
	LOGE("%s", text);
}

static void on_device_disconnected(void *context, ACameraDevice *device)
{
	(void)context;
	(void)device;
	atomic_store(&g_device_disconnected, 1);
}

static void on_device_error(void *context, ACameraDevice *device, int error)
{
	(void)context;
	(void)device;
	atomic_store(&g_device_error, error == 0 ? 1 : error);
}

static void on_session_closed(void *context, ACameraCaptureSession *session)
{
	(void)context;
	(void)session;
}

static void on_session_ready(void *context, ACameraCaptureSession *session)
{
	(void)context;
	(void)session;
}

static void on_session_active(void *context, ACameraCaptureSession *session)
{
	(void)context;
	(void)session;
}

static void release_handles(void)
{
	if (g_camera.session != NULL) {
		if (g_camera.repeating) {
			ACameraCaptureSession_stopRepeating(g_camera.session);
		}
		ACameraCaptureSession_close(g_camera.session);
		g_camera.session = NULL;
	}
	g_camera.repeating = false;
	if (g_camera.request != NULL) {
		ACaptureRequest_free(g_camera.request);
		g_camera.request = NULL;
	}
	if (g_camera.target != NULL) {
		ACameraOutputTarget_free(g_camera.target);
		g_camera.target = NULL;
	}
	if (g_camera.session_output != NULL) {
		ACaptureSessionOutput_free(g_camera.session_output);
		g_camera.session_output = NULL;
	}
	if (g_camera.outputs != NULL) {
		ACaptureSessionOutputContainer_free(g_camera.outputs);
		g_camera.outputs = NULL;
	}
	if (g_camera.device != NULL) {
		ACameraDevice_close(g_camera.device);
		g_camera.device = NULL;
	}
	if (g_camera.reader != NULL) {
		AImageReader_delete(g_camera.reader);
		g_camera.reader = NULL;
		g_camera.reader_window = NULL;
	}
	if (g_camera.manager != NULL) {
		ACameraManager_delete(g_camera.manager);
		g_camera.manager = NULL;
	}
}

static const char *facing_name(uint8_t facing)
{
	switch (facing) {
	case ACAMERA_LENS_FACING_BACK:
		return "back";
	case ACAMERA_LENS_FACING_FRONT:
		return "front";
	case ACAMERA_LENS_FACING_EXTERNAL:
		return "external";
	default:
		return "unknown";
	}
}

static bool enumerate_cameras(void)
{
	if (g_camera.controls.camera_count > 0) {
		return true;
	}
	ACameraIdList *ids = NULL;
	if (ACameraManager_getCameraIdList(g_camera.manager, &ids) != ACAMERA_OK) {
		return false;
	}
	int back_index = -1;
	for (int i = 0; i < ids->numCameras && g_camera.controls.camera_count < CAMERA_COUNT_MAX; i++) {
		CameraEntry *entry = &g_camera.controls.cameras[g_camera.controls.camera_count];
		snprintf(entry->id, sizeof(entry->id), "%s", ids->cameraIds[i]);
		entry->facing = 0;
		ACameraMetadata *chars = NULL;
		if (ACameraManager_getCameraCharacteristics(
				g_camera.manager, entry->id, &chars) == ACAMERA_OK) {
			ACameraMetadata_const_entry facing = { 0 };
			if (ACameraMetadata_getConstEntry(chars, ACAMERA_LENS_FACING, &facing)
					== ACAMERA_OK && facing.count > 0) {
				entry->facing = facing.data.u8[0];
			}
			ACameraMetadata_free(chars);
		}
		if (entry->facing == ACAMERA_LENS_FACING_BACK && back_index < 0) {
			back_index = g_camera.controls.camera_count;
		}
		g_camera.controls.camera_count++;
	}
	ACameraManager_deleteCameraIdList(ids);
	if (g_camera.controls.camera_count == 0) {
		return false;
	}
	g_camera.controls.camera_index = back_index >= 0 ? back_index : 0;
	return true;
}

static const char *camera_id(void)
{
	CameraControls *controls = &g_camera.controls;
	CAM_ASSERT(controls->camera_count > 0);
	CAM_ASSERT(controls->camera_index >= 0 && controls->camera_index < controls->camera_count);
	return controls->cameras[controls->camera_index].id;
}

static uint8_t camera_facing(void)
{
	CameraControls *controls = &g_camera.controls;
	CAM_ASSERT(controls->camera_index >= 0 && controls->camera_index < controls->camera_count);
	return controls->cameras[controls->camera_index].facing;
}

static uint8_t current_af_mode(void)
{
	CAM_ASSERT(g_camera.controls.af_mode_count > 0);
	CAM_ASSERT(g_camera.controls.af_mode_index < g_camera.controls.af_mode_count);
	return g_camera.controls.af_modes[g_camera.controls.af_mode_index];
}

static uint8_t current_awb_mode(void)
{
	CAM_ASSERT(g_camera.controls.awb_mode_count > 0);
	CAM_ASSERT(g_camera.controls.awb_mode_index < g_camera.controls.awb_mode_count);
	return g_camera.controls.awb_modes[g_camera.controls.awb_mode_index];
}

static void choose_stream_size(void)
{
	int32_t best_width = 640;
	int32_t best_height = 480;
	int64_t best_area = 0;
	ACameraMetadata *chars = NULL;
	if (ACameraManager_getCameraCharacteristics(
			g_camera.manager, camera_id(), &chars) != ACAMERA_OK) {
		goto done;
	}
	ACameraMetadata_const_entry configs = { 0 };
	if (ACameraMetadata_getConstEntry(
			chars, ACAMERA_SCALER_AVAILABLE_STREAM_CONFIGURATIONS, &configs) != ACAMERA_OK) {
		goto done;
	}
	for (uint32_t i = 0; i + 3 < configs.count; i += 4) {
		int32_t format = configs.data.i32[i];
		int32_t width = configs.data.i32[i + 1];
		int32_t height = configs.data.i32[i + 2];
		int32_t input = configs.data.i32[i + 3];
		if (input != 0 || format != AIMAGE_FORMAT_YUV_420_888) {
			continue;
		}
		if (width > STREAM_WIDTH_MAX || height > STREAM_HEIGHT_MAX) {
			continue;
		}
		int64_t area = (int64_t)width * height;
		if (area > best_area) {
			best_area = area;
			best_width = width;
			best_height = height;
		}
	}
done:
	if (chars != NULL) {
		ACameraMetadata_free(chars);
	}
	g_camera.status.width = best_width;
	g_camera.status.height = best_height;
}

static const char *af_mode_name(uint8_t mode)
{
	switch (mode) {
	case ACAMERA_CONTROL_AF_MODE_OFF:
		return "manual";
	case ACAMERA_CONTROL_AF_MODE_AUTO:
		return "auto";
	case ACAMERA_CONTROL_AF_MODE_MACRO:
		return "macro";
	case ACAMERA_CONTROL_AF_MODE_CONTINUOUS_VIDEO:
		return "continuous video";
	case ACAMERA_CONTROL_AF_MODE_CONTINUOUS_PICTURE:
		return "continuous picture";
	case ACAMERA_CONTROL_AF_MODE_EDOF:
		return "edof";
	default:
		return "unknown";
	}
}

static const char *awb_mode_name(uint8_t mode)
{
	switch (mode) {
	case ACAMERA_CONTROL_AWB_MODE_AUTO:
		return "auto";
	case ACAMERA_CONTROL_AWB_MODE_INCANDESCENT:
		return "incandescent";
	case ACAMERA_CONTROL_AWB_MODE_FLUORESCENT:
		return "fluorescent";
	case ACAMERA_CONTROL_AWB_MODE_WARM_FLUORESCENT:
		return "warm fluorescent";
	case ACAMERA_CONTROL_AWB_MODE_DAYLIGHT:
		return "daylight";
	case ACAMERA_CONTROL_AWB_MODE_CLOUDY_DAYLIGHT:
		return "cloudy";
	case ACAMERA_CONTROL_AWB_MODE_TWILIGHT:
		return "twilight";
	case ACAMERA_CONTROL_AWB_MODE_SHADE:
		return "shade";
	default:
		return "unknown";
	}
}

static void load_af_modes(ACameraMetadata *chars)
{
	ACameraMetadata_const_entry entry = { 0 };
	g_camera.controls.af_mode_count = 0;
	if (ACameraMetadata_getConstEntry(
			chars, ACAMERA_CONTROL_AF_AVAILABLE_MODES, &entry) == ACAMERA_OK) {
		for (uint32_t i = 0; i < entry.count && g_camera.controls.af_mode_count < MODE_COUNT_MAX; i++) {
			uint8_t mode = entry.data.u8[i];
			if (mode != ACAMERA_CONTROL_AF_MODE_OFF
					&& mode != ACAMERA_CONTROL_AF_MODE_AUTO
					&& mode != ACAMERA_CONTROL_AF_MODE_MACRO
					&& mode != ACAMERA_CONTROL_AF_MODE_CONTINUOUS_VIDEO
					&& mode != ACAMERA_CONTROL_AF_MODE_CONTINUOUS_PICTURE
					&& mode != ACAMERA_CONTROL_AF_MODE_EDOF) {
				continue;
			}
			g_camera.controls.af_modes[g_camera.controls.af_mode_count++] = mode;
		}
	}
	if (g_camera.controls.af_mode_count == 0) {
		g_camera.controls.af_modes[0] = ACAMERA_CONTROL_AF_MODE_OFF;
		g_camera.controls.af_mode_count = 1;
	}
	g_camera.controls.af_mode_index = 0;
	for (size_t i = 0; i < g_camera.controls.af_mode_count; i++) {
		if (g_camera.controls.af_modes[i] == ACAMERA_CONTROL_AF_MODE_CONTINUOUS_VIDEO) {
			g_camera.controls.af_mode_index = i;
		}
	}
}

static void load_awb_modes(ACameraMetadata *chars)
{
	ACameraMetadata_const_entry entry = { 0 };
	g_camera.controls.awb_mode_count = 0;
	if (ACameraMetadata_getConstEntry(
			chars, ACAMERA_CONTROL_AWB_AVAILABLE_MODES, &entry) == ACAMERA_OK) {
		for (uint32_t i = 0; i < entry.count && g_camera.controls.awb_mode_count < MODE_COUNT_MAX; i++) {
			uint8_t mode = entry.data.u8[i];
			if (mode == ACAMERA_CONTROL_AWB_MODE_OFF) {
				continue;
			}
			g_camera.controls.awb_modes[g_camera.controls.awb_mode_count++] = mode;
		}
	}
	if (g_camera.controls.awb_mode_count == 0) {
		g_camera.controls.awb_modes[0] = ACAMERA_CONTROL_AWB_MODE_AUTO;
		g_camera.controls.awb_mode_count = 1;
	}
	g_camera.controls.awb_mode_index = 0;
	for (size_t i = 0; i < g_camera.controls.awb_mode_count; i++) {
		if (g_camera.controls.awb_modes[i] == ACAMERA_CONTROL_AWB_MODE_AUTO) {
			g_camera.controls.awb_mode_index = i;
		}
	}
	LOGI("awb modes %zu, default %s", g_camera.controls.awb_mode_count,
		awb_mode_name(current_awb_mode()));
}

static void load_ranges(ACameraMetadata *chars)
{
	ACameraMetadata_const_entry entry = { 0 };
	CameraControls *controls = &g_camera.controls;
	controls->focus_distance_max = 0.0f;
	controls->focus_distance = 0.0f;
	if (ACameraMetadata_getConstEntry(
			chars, ACAMERA_LENS_INFO_MINIMUM_FOCUS_DISTANCE, &entry) == ACAMERA_OK
			&& entry.count > 0) {
		controls->focus_distance_max = entry.data.f[0];
	}
	controls->ev_min = 0;
	controls->ev_max = 0;
	controls->ev_step = 1.0f;
	controls->ev = 0;
	if (ACameraMetadata_getConstEntry(
			chars, ACAMERA_CONTROL_AE_COMPENSATION_RANGE, &entry) == ACAMERA_OK
			&& entry.count >= 2) {
		controls->ev_min = entry.data.i32[0];
		controls->ev_max = entry.data.i32[1];
	}
	if (ACameraMetadata_getConstEntry(
			chars, ACAMERA_CONTROL_AE_COMPENSATION_STEP, &entry) == ACAMERA_OK
			&& entry.count > 0 && entry.data.r[0].denominator != 0) {
		controls->ev_step = (float)entry.data.r[0].numerator
			/ (float)entry.data.r[0].denominator;
	}
	controls->iso_min = 100;
	controls->iso_max = 3200;
	controls->iso = 400;
	if (ACameraMetadata_getConstEntry(
			chars, ACAMERA_SENSOR_INFO_SENSITIVITY_RANGE, &entry) == ACAMERA_OK
			&& entry.count >= 2) {
		controls->iso_min = entry.data.i32[0];
		controls->iso_max = entry.data.i32[1];
		controls->iso = clamp_i32(400, controls->iso_min, controls->iso_max);
	}
	controls->exposure_min_ns = 1000;
	controls->exposure_max_ns = 33333333;
	controls->exposure_ns = 33333333;
	if (ACameraMetadata_getConstEntry(
			chars, ACAMERA_SENSOR_INFO_EXPOSURE_TIME_RANGE, &entry) == ACAMERA_OK
			&& entry.count >= 2) {
		controls->exposure_min_ns = entry.data.i64[0];
		controls->exposure_max_ns = entry.data.i64[1];
		controls->exposure_ns = clamp_i64(
			33333333, controls->exposure_min_ns, controls->exposure_max_ns);
	}
	controls->ae_manual = false;
	controls->sensor_orientation = 0;
	if (ACameraMetadata_getConstEntry(
			chars, ACAMERA_SENSOR_ORIENTATION, &entry) == ACAMERA_OK
			&& entry.count > 0) {
		controls->sensor_orientation = entry.data.i32[0];
	}
}

static void load_capabilities(void)
{
	ACameraMetadata *chars = NULL;
	if (ACameraManager_getCameraCharacteristics(
			g_camera.manager, camera_id(), &chars) != ACAMERA_OK) {
		return;
	}
	load_af_modes(chars);
	load_awb_modes(chars);
	load_ranges(chars);
	ACameraMetadata_free(chars);
}

static bool has_manual_exposure(void)
{
	return g_camera.controls.iso_max > g_camera.controls.iso_min
		&& g_camera.controls.exposure_max_ns > g_camera.controls.exposure_min_ns;
}

static void sync_status_controls(void)
{
	CameraControls *controls = &g_camera.controls;
	CameraPocStatus *status = &g_camera.status;
	status->camera_count = controls->camera_count;
	status->camera_index = controls->camera_index;
	snprintf(status->camera_facing, sizeof(status->camera_facing), "%s", facing_name(camera_facing()));
	snprintf(status->focus_mode, sizeof(status->focus_mode), "%s", af_mode_name(current_af_mode()));
	status->focus_manual = current_af_mode() == ACAMERA_CONTROL_AF_MODE_OFF;
	status->focus_supported = controls->focus_distance_max > 0.0f;
	status->focus_distance = controls->focus_distance;
	status->focus_distance_max = controls->focus_distance_max;
	status->ae_manual = controls->ae_manual;
	status->manual_exposure_supported = has_manual_exposure();
	status->ev = controls->ev;
	status->ev_min = controls->ev_min;
	status->ev_max = controls->ev_max;
	status->ev_step = controls->ev_step;
	status->iso = controls->iso;
	status->iso_min = controls->iso_min;
	status->iso_max = controls->iso_max;
	status->exposure_ns = controls->exposure_ns;
	status->exposure_min_ns = controls->exposure_min_ns;
	status->exposure_max_ns = controls->exposure_max_ns;
	snprintf(status->wb_mode, sizeof(status->wb_mode), "%s", awb_mode_name(current_awb_mode()));
}

static void configure_request_entries(void)
{
	CameraControls *controls = &g_camera.controls;
	ACaptureRequest *request = g_camera.request;
	if (request == NULL) {
		return;
	}
	uint8_t control_mode = ACAMERA_CONTROL_MODE_AUTO;
	ACaptureRequest_setEntry_u8(request, ACAMERA_CONTROL_MODE, 1, &control_mode);
	uint8_t af_mode = current_af_mode();
	ACaptureRequest_setEntry_u8(request, ACAMERA_CONTROL_AF_MODE, 1, &af_mode);
	if (af_mode == ACAMERA_CONTROL_AF_MODE_OFF) {
		ACaptureRequest_setEntry_float(
			request, ACAMERA_LENS_FOCUS_DISTANCE, 1, &controls->focus_distance);
	}
	if (controls->ae_manual) {
		uint8_t ae_mode = ACAMERA_CONTROL_AE_MODE_OFF;
		ACaptureRequest_setEntry_u8(request, ACAMERA_CONTROL_AE_MODE, 1, &ae_mode);
		ACaptureRequest_setEntry_i32(
			request, ACAMERA_SENSOR_SENSITIVITY, 1, &controls->iso);
		ACaptureRequest_setEntry_i64(
			request, ACAMERA_SENSOR_EXPOSURE_TIME, 1, &controls->exposure_ns);
	} else {
		uint8_t ae_mode = ACAMERA_CONTROL_AE_MODE_ON;
		ACaptureRequest_setEntry_u8(request, ACAMERA_CONTROL_AE_MODE, 1, &ae_mode);
		ACaptureRequest_setEntry_i32(
			request, ACAMERA_CONTROL_AE_EXPOSURE_COMPENSATION, 1, &controls->ev);
	}
	uint8_t awb_mode = current_awb_mode();
	ACaptureRequest_setEntry_u8(request, ACAMERA_CONTROL_AWB_MODE, 1, &awb_mode);
}

static void apply_request(void)
{
	if (g_camera.request == NULL) {
		return;
	}
	configure_request_entries();
	if (g_camera.session == NULL) {
		return;
	}
	ACaptureRequest **requests = &g_camera.request;
	camera_status_t status = ACameraCaptureSession_setRepeatingRequest(
		g_camera.session, NULL, 1, requests, NULL);
	if (status != ACAMERA_OK) {
		LOGE("setRepeatingRequest after control change failed (%d)", (int)status);
	}
}

static bool open_reader(void)
{
	media_status_t status = AImageReader_new(
		g_camera.status.width, g_camera.status.height,
		AIMAGE_FORMAT_YUV_420_888, FRAME_QUEUE_MAX, &g_camera.reader);
	if (status != AMEDIA_OK) {
		LOGE("AImageReader_new(%dx%d) failed (%d)",
			g_camera.status.width, g_camera.status.height, (int)status);
		return false;
	}
	status = AImageReader_getWindow(g_camera.reader, &g_camera.reader_window);
	if (status != AMEDIA_OK) {
		LOGE("AImageReader_getWindow failed (%d)", (int)status);
		return false;
	}
	return true;
}

static bool open_device_and_session(void)
{
	ACameraDevice_StateCallbacks device_callbacks = {
		.context = NULL,
		.onDisconnected = on_device_disconnected,
		.onError = on_device_error,
	};
	camera_status_t status = ACameraManager_openCamera(
		g_camera.manager, camera_id(), &device_callbacks, &g_camera.device);
	if (status != ACAMERA_OK) {
		LOGE("openCamera failed (%d)", (int)status);
		return false;
	}
	status = ACameraDevice_createCaptureRequest(
		g_camera.device, TEMPLATE_PREVIEW, &g_camera.request);
	if (status != ACAMERA_OK) {
		LOGE("createCaptureRequest failed (%d)", (int)status);
		return false;
	}
	configure_request_entries();
	status = ACameraOutputTarget_create(g_camera.reader_window, &g_camera.target);
	if (status != ACAMERA_OK) {
		LOGE("ACameraOutputTarget_create failed (%d)", (int)status);
		return false;
	}
	status = ACaptureRequest_addTarget(g_camera.request, g_camera.target);
	if (status != ACAMERA_OK) {
		LOGE("ACaptureRequest_addTarget failed (%d)", (int)status);
		return false;
	}
	status = ACaptureSessionOutput_create(g_camera.reader_window, &g_camera.session_output);
	if (status != ACAMERA_OK) {
		LOGE("ACaptureSessionOutput_create failed (%d)", (int)status);
		return false;
	}
	status = ACaptureSessionOutputContainer_create(&g_camera.outputs);
	if (status != ACAMERA_OK) {
		LOGE("ACaptureSessionOutputContainer_create failed (%d)", (int)status);
		return false;
	}
	status = ACaptureSessionOutputContainer_add(g_camera.outputs, g_camera.session_output);
	if (status != ACAMERA_OK) {
		LOGE("ACaptureSessionOutputContainer_add failed (%d)", (int)status);
		return false;
	}
	ACameraCaptureSession_stateCallbacks session_callbacks = {
		.context = NULL,
		.onClosed = on_session_closed,
		.onReady = on_session_ready,
		.onActive = on_session_active,
	};
	status = ACameraDevice_createCaptureSession(
		g_camera.device, g_camera.outputs, &session_callbacks, &g_camera.session);
	if (status != ACAMERA_OK) {
		LOGE("createCaptureSession failed (%d)", (int)status);
		return false;
	}
	ACaptureRequest **requests = &g_camera.request;
	status = ACameraCaptureSession_setRepeatingRequest(
		g_camera.session, NULL, 1, requests, NULL);
	if (status != ACAMERA_OK) {
		LOGE("setRepeatingRequest failed (%d)", (int)status);
		return false;
	}
	g_camera.repeating = true;
	return true;
}

static bool try_start_size(int32_t width, int32_t height)
{
	CAM_ASSERT(width > 0 && height > 0);
	CAM_ASSERT(width <= STREAM_WIDTH_MAX && height <= STREAM_HEIGHT_MAX);
	g_camera.status.width = width;
	g_camera.status.height = height;
	if (!open_reader()) {
		release_handles();
		return false;
	}
	if (!open_device_and_session()) {
		release_handles();
		return false;
	}
	return true;
}

void camera_poc_start(void)
{
	if (g_camera.status.state == CAMERA_POC_OPENING
			|| g_camera.status.state == CAMERA_POC_STREAMING) {
		return;
	}
	release_handles();
	g_camera.status.state = CAMERA_POC_OPENING;
	g_camera.status.error[0] = '\0';
	g_camera.status.frames_total = 0;
	g_camera.status.fps = 0;
	g_camera.window_frames = 0;
	g_camera.window_start_ns = monotonic_ns();
	atomic_store(&g_device_error, 0);
	atomic_store(&g_device_disconnected, 0);

	g_camera.manager = ACameraManager_create();
	if (g_camera.manager == NULL) {
		set_error("ACameraManager_create failed");
		return;
	}
	if (!enumerate_cameras()) {
		release_handles();
		set_error("no camera found");
		return;
	}
	load_capabilities();
	choose_stream_size();
	int32_t width = g_camera.status.width;
	int32_t height = g_camera.status.height;
	if (!try_start_size(width, height)
			&& !try_start_size(1920, 1080)
			&& !try_start_size(1280, 720)) {
		set_error("could not start any supported stream size");
		return;
	}
	sync_status_controls();
	g_camera.status.state = CAMERA_POC_STREAMING;
	LOGI("camera %s (%s) streaming %dx%d",
		camera_id(), facing_name(camera_facing()),
		g_camera.status.width, g_camera.status.height);
}

void camera_poc_stop(void)
{
	release_handles();
	g_camera.status.state = CAMERA_POC_IDLE;
	g_camera.status.fps = 0;
}

void camera_poc_shutdown(void)
{
	camera_poc_stop();
}

static uint8_t clamp_u8(int value)
{
	if (value < 0) {
		return 0;
	}
	if (value > 255) {
		return 255;
	}
	return (uint8_t)value;
}

// rawdraw's texture shader swizzles sampled texels with .wzyx, so texture
// memory must hold ABGR bytes; the uint32 value is 0xRRGGBBAA.
static uint32_t yuv_to_rawdraw_rgba(uint8_t y, uint8_t u, uint8_t v)
{
	// Full-range BT.601: Camera2 YUV output here reaches Y=255, so the
	// limited-range (Y-16)*1.164 form would darken and tint the image.
	int d = (int)u - 128;
	int e = (int)v - 128;
	uint32_t red = clamp_u8((int)y + ((359 * e) >> 8));
	uint32_t green = clamp_u8((int)y - ((88 * d + 183 * e) >> 8));
	uint32_t blue = clamp_u8((int)y + ((454 * d) >> 8));
	return (red << 24) | (green << 16) | (blue << 8) | 0xFFu;
}

typedef struct {
	int32_t row_stride;
	int32_t pixel_stride;
	int length;
	const uint8_t *data;
} PlaneView;

static uint8_t sample_plane(const PlaneView *plane, int x, int y)
{
	int offset = y * plane->row_stride + x * plane->pixel_stride;
	if (plane->data == NULL || offset < 0 || offset >= plane->length) {
		return 128;
	}
	return plane->data[offset];
}

static void rotated_to_source(int rotated_x, int rotated_y,
		int width, int height, int rotation, int *source_x, int *source_y)
{
	switch (rotation) {
	case 90:
		*source_x = rotated_y;
		*source_y = height - 1 - rotated_x;
		break;
	case 180:
		*source_x = width - 1 - rotated_x;
		*source_y = height - 1 - rotated_y;
		break;
	case 270:
		*source_x = width - 1 - rotated_y;
		*source_y = rotated_x;
		break;
	default:
		*source_x = rotated_x;
		*source_y = rotated_y;
		break;
	}
	if (*source_x < 0) {
		*source_x = 0;
	}
	if (*source_y < 0) {
		*source_y = 0;
	}
	if (*source_x >= width) {
		*source_x = width - 1;
	}
	if (*source_y >= height) {
		*source_y = height - 1;
	}
}

static void update_preview(int32_t width, int32_t height,
		const PlaneView *y_plane, const PlaneView *u_plane, const PlaneView *v_plane)
{
	int rotation = g_camera.controls.sensor_orientation % 360;
	bool mirror = camera_facing() == ACAMERA_LENS_FACING_FRONT;
	int rotated_width = (rotation == 90 || rotation == 270) ? height : width;
	int rotated_height = (rotation == 90 || rotation == 270) ? width : height;
	int crop_width;
	int crop_height;
	if ((int64_t)rotated_width * CAMERA_PREVIEW_HEIGHT
			> (int64_t)rotated_height * CAMERA_PREVIEW_WIDTH) {
		crop_height = rotated_height;
		crop_width = (int)((int64_t)rotated_height * CAMERA_PREVIEW_WIDTH
			/ CAMERA_PREVIEW_HEIGHT);
	} else {
		crop_width = rotated_width;
		crop_height = (int)((int64_t)rotated_width * CAMERA_PREVIEW_HEIGHT
			/ CAMERA_PREVIEW_WIDTH);
	}
	int crop_x = (rotated_width - crop_width) / 2;
	int crop_y = (rotated_height - crop_height) / 2;
	int offset_x = width / CAMERA_PREVIEW_WIDTH / 2;
	int offset_y = height / CAMERA_PREVIEW_HEIGHT / 2;
	if (offset_x < 1) {
		offset_x = 1;
	}
	if (offset_y < 1) {
		offset_y = 1;
	}
	for (int py = 0; py < CAMERA_PREVIEW_HEIGHT; py++) {
		int rotated_y = crop_y + py * crop_height / CAMERA_PREVIEW_HEIGHT;
		for (int px = 0; px < CAMERA_PREVIEW_WIDTH; px++) {
			int rotated_x = crop_x + px * crop_width / CAMERA_PREVIEW_WIDTH;
			if (mirror) {
				rotated_x = rotated_width - 1 - rotated_x;
			}
			int source_x;
			int source_y;
			rotated_to_source(rotated_x, rotated_y, width, height, rotation,
				&source_x, &source_y);
			int y_sum = sample_plane(y_plane, source_x, source_y);
			y_sum += sample_plane(y_plane, source_x + offset_x, source_y);
			y_sum += sample_plane(y_plane, source_x, source_y + offset_y);
			y_sum += sample_plane(y_plane, source_x + offset_x, source_y + offset_y);
			uint8_t luma = (uint8_t)(y_sum / 4);
			uint8_t chroma_u = sample_plane(u_plane, source_x / 2, source_y / 2);
			uint8_t chroma_v = sample_plane(v_plane, source_x / 2, source_y / 2);
			int index = py * CAMERA_PREVIEW_WIDTH + px;
			CAM_ASSERT(index >= 0 && index < PREVIEW_PIXELS);
			g_camera.status.preview[index] =
				yuv_to_rawdraw_rgba(luma, chroma_u, chroma_v);
		}
	}
}

static bool read_plane(AImage *image, int index, PlaneView *plane)
{
	uint8_t *data = NULL;
	int length = 0;
	if (AImage_getPlaneRowStride(image, index, &plane->row_stride) != AMEDIA_OK
			|| AImage_getPlanePixelStride(image, index, &plane->pixel_stride) != AMEDIA_OK
			|| AImage_getPlaneData(image, index, &data, &length) != AMEDIA_OK
			|| data == NULL) {
		return false;
	}
	plane->data = data;
	plane->length = length;
	return true;
}

static void update_from_image(AImage *image)
{
	int32_t width = 0;
	int32_t height = 0;
	PlaneView y_plane = { 0 };
	PlaneView u_plane = { 0 };
	PlaneView v_plane = { 0 };
	if (AImage_getWidth(image, &width) != AMEDIA_OK
			|| AImage_getHeight(image, &height) != AMEDIA_OK
			|| width <= 0 || height <= 0
			|| !read_plane(image, 0, &y_plane)
			|| !read_plane(image, 1, &u_plane)
			|| !read_plane(image, 2, &v_plane)) {
		return;
	}
	update_preview(width, height, &y_plane, &u_plane, &v_plane);
	int64_t timestamp = 0;
	if (AImage_getTimestamp(image, &timestamp) == AMEDIA_OK && timestamp >= 0) {
		g_camera.status.last_timestamp_ns = (uint64_t)timestamp;
	}
	g_camera.status.width = width;
	g_camera.status.height = height;
	g_camera.status.frames_total++;
	g_camera.window_frames++;
	uint64_t now = monotonic_ns();
	uint64_t elapsed = now - g_camera.window_start_ns;
	if (elapsed >= FPS_WINDOW_NS) {
		g_camera.status.fps = (uint32_t)((uint64_t)g_camera.window_frames * FPS_WINDOW_NS / elapsed);
		g_camera.window_frames = 0;
		g_camera.window_start_ns = now;
	}
}

void camera_poc_poll(void)
{
	int disconnected = atomic_exchange(&g_device_disconnected, 0);
	int error = atomic_exchange(&g_device_error, 0);
	if (disconnected != 0 || error != 0) {
		release_handles();
		if (disconnected != 0) {
			set_error("camera disconnected");
		} else {
			char text[CAMERA_ERROR_MAX];
			snprintf(text, sizeof(text), "camera error (%d)", error);
			set_error(text);
		}
		return;
	}
	if (g_camera.reader == NULL) {
		return;
	}
	AImage *image = NULL;
	if (AImageReader_acquireLatestImage(g_camera.reader, &image) != AMEDIA_OK) {
		return;
	}
	if (image != NULL) {
		update_from_image(image);
		AImage_delete(image);
	}
}

const CameraPocStatus *camera_poc_status(void)
{
	return &g_camera.status;
}

void camera_poc_select_next(void)
{
	if (g_camera.controls.camera_count < 2) {
		return;
	}
	g_camera.controls.camera_index =
		(g_camera.controls.camera_index + 1) % g_camera.controls.camera_count;
	camera_poc_stop();
	camera_poc_start();
}

void camera_poc_select_previous(void)
{
	if (g_camera.controls.camera_count < 2) {
		return;
	}
	g_camera.controls.camera_index =
		(g_camera.controls.camera_index + g_camera.controls.camera_count - 1)
		% g_camera.controls.camera_count;
	camera_poc_stop();
	camera_poc_start();
}

void camera_poc_cycle_focus_mode(void)
{
	if (g_camera.controls.af_mode_count < 2) {
		return;
	}
	g_camera.controls.af_mode_index =
		(g_camera.controls.af_mode_index + 1) % g_camera.controls.af_mode_count;
	LOGI("focus mode %s", af_mode_name(current_af_mode()));
	sync_status_controls();
	apply_request();
}

void camera_poc_adjust_focus(int direction)
{
	CameraControls *controls = &g_camera.controls;
	if (controls->focus_distance_max <= 0.0f) {
		return;
	}
	if (current_af_mode() != ACAMERA_CONTROL_AF_MODE_OFF) {
		for (size_t i = 0; i < controls->af_mode_count; i++) {
			if (controls->af_modes[i] == ACAMERA_CONTROL_AF_MODE_OFF) {
				controls->af_mode_index = i;
				LOGI("focus manual (from focus button)");
				break;
			}
		}
	}
	if (current_af_mode() != ACAMERA_CONTROL_AF_MODE_OFF) {
		return;
	}
	float step = controls->focus_distance_max / 20.0f;
	controls->focus_distance = clamp_f32(
		controls->focus_distance + (float)direction * step,
		0.0f, controls->focus_distance_max);
	LOGI("focus distance %.2f", (double)controls->focus_distance);
	sync_status_controls();
	apply_request();
}

void camera_poc_toggle_ae(void)
{
	if (!has_manual_exposure()) {
		return;
	}
	g_camera.controls.ae_manual = !g_camera.controls.ae_manual;
	LOGI("ae %s", g_camera.controls.ae_manual ? "manual" : "auto");
	sync_status_controls();
	apply_request();
}

void camera_poc_adjust_ev(int direction)
{
	CameraControls *controls = &g_camera.controls;
	if (controls->ae_manual) {
		return;
	}
	controls->ev = clamp_i32(controls->ev + direction, controls->ev_min, controls->ev_max);
	LOGI("ev %d (%.1f)", controls->ev, (double)((float)controls->ev * controls->ev_step));
	sync_status_controls();
	apply_request();
}

void camera_poc_adjust_iso(int direction)
{
	CameraControls *controls = &g_camera.controls;
	if (!has_manual_exposure()) {
		return;
	}
	if (!controls->ae_manual) {
		controls->ae_manual = true;
		LOGI("ae manual (from ISO button)");
	}
	int32_t step = (controls->iso_max - controls->iso_min) / 20;
	if (step < 1) {
		step = 1;
	}
	controls->iso = clamp_i32(controls->iso + direction * step,
		controls->iso_min, controls->iso_max);
	LOGI("iso %d", controls->iso);
	sync_status_controls();
	apply_request();
}

void camera_poc_adjust_shutter(int direction)
{
	CameraControls *controls = &g_camera.controls;
	if (!has_manual_exposure()) {
		return;
	}
	if (!controls->ae_manual) {
		controls->ae_manual = true;
		LOGI("ae manual (from shutter button)");
	}
	int64_t step = (controls->exposure_max_ns - controls->exposure_min_ns) / 20;
	if (step < 1000) {
		step = 1000;
	}
	controls->exposure_ns = clamp_i64(controls->exposure_ns + (int64_t)direction * step,
		controls->exposure_min_ns, controls->exposure_max_ns);
	LOGI("shutter %lld ns", (long long)controls->exposure_ns);
	sync_status_controls();
	apply_request();
}

void camera_poc_cycle_wb(int direction)
{
	if (g_camera.controls.awb_mode_count < 2) {
		return;
	}
	size_t count = g_camera.controls.awb_mode_count;
	g_camera.controls.awb_mode_index =
		(g_camera.controls.awb_mode_index + count + (direction > 0 ? 1 : count - 1)) % count;
	LOGI("white balance %s", awb_mode_name(current_awb_mode()));
	sync_status_controls();
	apply_request();
}
