#ifndef APP_PERMISSION_H
#define APP_PERMISSION_H

#include <stdbool.h>

bool app_has_camera_permission(void);
void app_request_camera_permission(void);

#endif
