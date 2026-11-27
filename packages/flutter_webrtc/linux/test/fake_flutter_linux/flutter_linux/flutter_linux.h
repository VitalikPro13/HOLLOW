// Test-only stand-in for the Flutter Linux embedder header: just the types and
// calls the plugin's client wrapper (linux/flutter/) uses, so the wrapper
// compiles against a fake engine (texture_registrar_race_test.cc) on any host
// with GLib.
#ifndef HOLLOW_TEST_FAKE_FLUTTER_LINUX_H_
#define HOLLOW_TEST_FAKE_FLUTTER_LINUX_H_

#include <gio/gio.h>
#include <glib-object.h>
#include <stdint.h>

G_BEGIN_DECLS

typedef struct _FlTexture FlTexture;
#define FL_TEXTURE(o) ((FlTexture*)(o))

typedef struct _FlTextureRegistrar FlTextureRegistrar;
typedef struct _FlPluginRegistrar FlPluginRegistrar;

typedef struct _FlBinaryMessenger FlBinaryMessenger;
#define FL_BINARY_MESSENGER(o) ((FlBinaryMessenger*)(o))
typedef struct _FlBinaryMessengerResponseHandle FlBinaryMessengerResponseHandle;
typedef void (*FlBinaryMessengerMessageHandler)(
    FlBinaryMessenger* messenger,
    const gchar* channel,
    GBytes* message,
    FlBinaryMessengerResponseHandle* response_handle,
    gpointer user_data);

G_DECLARE_DERIVABLE_TYPE(FlPixelBufferTexture,
                         fl_pixel_buffer_texture,
                         FL,
                         PIXEL_BUFFER_TEXTURE,
                         GObject)

struct _FlPixelBufferTextureClass {
  GObjectClass parent_class;
  gboolean (*copy_pixels)(FlPixelBufferTexture* texture,
                          const uint8_t** buffer,
                          uint32_t* width,
                          uint32_t* height,
                          GError** error);
};

gboolean fl_texture_registrar_register_texture(FlTextureRegistrar* registrar,
                                               FlTexture* texture);
gboolean fl_texture_registrar_mark_texture_frame_available(
    FlTextureRegistrar* registrar,
    FlTexture* texture);
gboolean fl_texture_registrar_unregister_texture(FlTextureRegistrar* registrar,
                                                 FlTexture* texture);

void fl_binary_messenger_send_on_channel(FlBinaryMessenger* messenger,
                                         const gchar* channel,
                                         GBytes* message,
                                         GCancellable* cancellable,
                                         GAsyncReadyCallback callback,
                                         gpointer user_data);
GBytes* fl_binary_messenger_send_on_channel_finish(FlBinaryMessenger* messenger,
                                                   GAsyncResult* result,
                                                   GError** error);
gboolean fl_binary_messenger_send_response(
    FlBinaryMessenger* messenger,
    FlBinaryMessengerResponseHandle* response_handle,
    GBytes* response,
    GError** error);
void fl_binary_messenger_set_message_handler_on_channel(
    FlBinaryMessenger* messenger,
    const gchar* channel,
    FlBinaryMessengerMessageHandler handler,
    gpointer user_data,
    GDestroyNotify destroy_notify);

G_END_DECLS

#endif  // HOLLOW_TEST_FAKE_FLUTTER_LINUX_H_
