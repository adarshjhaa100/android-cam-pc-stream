// Runtime camera permission through JNI.
//
// rawdrawandroid's helper reads the activity JNIEnv from the native thread,
// which aborts under Android 16's CheckJNI. Attach the current thread
// properly and call Activity.checkSelfPermission/requestPermissions instead.

#include "app_permission.h"

#include <android/log.h>
#include <android_native_app_glue.h>
#include <jni.h>

#include "CNFGAndroid.h"

#define LOG_TAG "AndroidCam"
#define LOGI(...) __android_log_print(ANDROID_LOG_INFO, LOG_TAG, __VA_ARGS__)
#define LOGE(...) __android_log_print(ANDROID_LOG_ERROR, LOG_TAG, __VA_ARGS__)

#define CAMERA_PERMISSION "android.permission.CAMERA"
#define PERMISSION_GRANTED 0

static JNIEnv *attach_env(bool *attached)
{
	JavaVM *vm = gapp->activity->vm;
	JNIEnv *env = NULL;
	*attached = false;
	jint result = (*vm)->GetEnv(vm, (void **)&env, JNI_VERSION_1_6);
	if (result == JNI_EDETACHED) {
		if ((*vm)->AttachCurrentThread(vm, &env, NULL) != JNI_OK) {
			LOGE("AttachCurrentThread failed");
			return NULL;
		}
		*attached = true;
	}
	return env;
}

static void detach_env(bool attached)
{
	if (attached) {
		JavaVM *vm = gapp->activity->vm;
		(*vm)->DetachCurrentThread(vm);
	}
}

static void log_and_clear_exception(JNIEnv *env)
{
	if ((*env)->ExceptionCheck(env)) {
		(*env)->ExceptionDescribe(env);
		(*env)->ExceptionClear(env);
	}
}

bool app_has_camera_permission(void)
{
	bool attached = false;
	JNIEnv *env = attach_env(&attached);
	if (env == NULL) {
		return false;
	}
	bool granted = false;
	jobject activity = gapp->activity->clazz;
	jclass activity_class = (*env)->GetObjectClass(env, activity);
	if (activity_class != NULL) {
		jmethodID check = (*env)->GetMethodID(
			env, activity_class, "checkSelfPermission", "(Ljava/lang/String;)I");
		if (check != NULL) {
			jstring permission = (*env)->NewStringUTF(env, CAMERA_PERMISSION);
			if (permission != NULL) {
				granted = (*env)->CallIntMethod(env, activity, check, permission)
					== PERMISSION_GRANTED;
				(*env)->DeleteLocalRef(env, permission);
			}
		}
	}
	log_and_clear_exception(env);
	detach_env(attached);
	return granted;
}

void app_request_camera_permission(void)
{
	bool attached = false;
	JNIEnv *env = attach_env(&attached);
	if (env == NULL) {
		return;
	}
	jobject activity = gapp->activity->clazz;
	jclass activity_class = (*env)->GetObjectClass(env, activity);
	if (activity_class != NULL) {
		jclass string_class = (*env)->FindClass(env, "java/lang/String");
		jmethodID request = (*env)->GetMethodID(
			env, activity_class, "requestPermissions", "([Ljava/lang/String;I)V");
		if (string_class != NULL && request != NULL) {
			jobjectArray permissions = (*env)->NewObjectArray(env, 1, string_class, NULL);
			jstring permission = (*env)->NewStringUTF(env, CAMERA_PERMISSION);
			if (permissions != NULL && permission != NULL) {
				(*env)->SetObjectArrayElement(env, permissions, 0, permission);
				LOGI("requesting camera permission");
				(*env)->CallVoidMethod(env, activity, request, permissions, 0);
			}
			if (permission != NULL) {
				(*env)->DeleteLocalRef(env, permission);
			}
			if (permissions != NULL) {
				(*env)->DeleteLocalRef(env, permissions);
			}
		}
	}
	log_and_clear_exception(env);
	detach_env(attached);
}
