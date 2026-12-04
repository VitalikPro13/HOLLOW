#include "include/desktop_drop/desktop_drop_plugin.h"

#include <flutter_linux/flutter_linux.h>
#include <gio/gio.h>
#include <gtk/gtk.h>
#include <stdlib.h>
#include <string.h>
#include <sys/utsname.h>

#define DESKTOP_DROP_PLUGIN(obj) \
  (G_TYPE_CHECK_INSTANCE_CAST((obj), desktop_drop_plugin_get_type(), \
                              DesktopDropPlugin))

struct _DesktopDropPlugin {
  GObject parent_instance;
};

static gboolean isKDE = FALSE;
static gboolean ignoreNext = FALSE;

static const gchar kPortalTarget[] = "application/vnd.portal.filetransfer";

// A source may keep its transfer only while the drag lasts (KDE stops it
// once the drop finishes), so the portal is asked before the drop finishes.
// It answers in milliseconds; the bound keeps a late drop from landing long
// after the user moved on.
static const gint kPortalTimeoutMs = 2000;

G_DEFINE_TYPE(DesktopDropPlugin, desktop_drop_plugin, g_object_get_type())

// The one drop still open while its portal key (or its fallback URI list)
// is resolved. New drags are refused until it ends.
typedef struct {
  GtkWidget *widget;
  GdkDragContext *drag_context;
  FlMethodChannel *channel;
  gulong destroy_handler;
  gboolean view_alive;
  gboolean awaiting_fallback;
  guint generation;
  gint x;
  gint y;
  guint time;
} PendingDrop;

static PendingDrop *pending = nullptr;
// Bumped when another drag shows up while a drop is pending.
static guint drag_generation = 0;
// The context of the latest drag motion, compared only, never dereferenced.
// GTK 3 on Wayland reuses one context per seat for every drag.
static GdkDragContext *motion_context = nullptr;

static void send_drop(FlMethodChannel *channel, const gchar *method_name,
                      const gchar *payload, gint x, gint y) {
  double point[] = {double(x), double(y)};
  g_autoptr(FlValue) args = fl_value_new_list();
  fl_value_append(args, fl_value_new_string(payload));
  fl_value_append(args, fl_value_new_float_list(point, 2));
  fl_method_channel_invoke_method(channel, method_name, args,
                                  nullptr, nullptr, nullptr);
}

static void on_view_destroy(GtkWidget *widget, gpointer user_data) {
  static_cast<PendingDrop *>(user_data)->view_alive = FALSE;
}

static gboolean pending_is_current() {
  return pending->generation == drag_generation;
}

static void start_pending(GtkWidget *widget, GdkDragContext *drag_context,
                          FlMethodChannel *channel, gint x, gint y, guint time) {
  pending = g_new0(PendingDrop, 1);
  pending->widget = GTK_WIDGET(g_object_ref(widget));
  pending->drag_context = GDK_DRAG_CONTEXT(g_object_ref(drag_context));
  pending->channel = FL_METHOD_CHANNEL(g_object_ref(channel));
  pending->view_alive = TRUE;
  pending->destroy_handler = g_signal_connect(
      widget, "destroy", G_CALLBACK(on_view_destroy), pending);
  pending->generation = drag_generation;
  pending->x = x;
  pending->y = y;
  pending->time = time;
}

// The only way a pending drop ends. A superseded drop whose context now
// belongs to the newer drag (Wayland) is left unfinished: finishing it would
// end the newer drag instead.
static void finish_pending(gboolean success) {
  PendingDrop *drop = pending;
  pending = nullptr;
  if (drop->generation == drag_generation ||
      drop->drag_context != motion_context) {
    gtk_drag_finish(drop->drag_context, success, FALSE, drop->time);
  }
  if (g_signal_handler_is_connected(drop->widget, drop->destroy_handler)) {
    g_signal_handler_disconnect(drop->widget, drop->destroy_handler);
  }
  g_object_unref(drop->widget);
  g_object_unref(drop->drag_context);
  g_object_unref(drop->channel);
  g_free(drop);
}

// Asks the source for its URI list (or plain text) instead. A superseded
// drop asks nothing: the selection already belongs to the newer drag.
static void pending_fallback() {
  if (!pending_is_current() || !pending->view_alive) {
    finish_pending(FALSE);
    return;
  }
  GtkTargetList *targets = gtk_target_list_new(nullptr, 0);
  gtk_target_list_add_uri_targets(targets, 0);
  gtk_target_list_add(targets, gdk_atom_intern_static_string("STRING"), 0, 0);
  GdkAtom target =
      gtk_drag_dest_find_target(pending->widget, pending->drag_context, targets);
  gtk_target_list_unref(targets);
  if (target == GDK_NONE) {
    finish_pending(FALSE);
    return;
  }
  pending->awaiting_fallback = TRUE;
  gtk_drag_get_data(pending->widget, pending->drag_context, target,
                    pending->time);
}

// RetrieveFiles' paths in the text/uri-list form Dart already parses.
static gchar *paths_to_uri_list(GVariant *reply) {
  g_autoptr(GVariant) paths = g_variant_get_child_value(reply, 0);
  GString *uris = g_string_new(nullptr);
  gsize count = g_variant_n_children(paths);
  for (gsize i = 0; i < count; i++) {
    g_autoptr(GVariant) item = g_variant_get_child_value(paths, i);
    g_autofree gchar *uri =
        g_filename_to_uri(g_variant_get_string(item, nullptr), nullptr, nullptr);
    if (uri == nullptr) {
      continue;
    }
    if (uris->len > 0) {
      g_string_append_c(uris, '\n');
    }
    g_string_append(uris, uri);
  }
  return g_string_free(uris, FALSE);
}

static void on_portal_files_retrieved(GObject *source, GAsyncResult *result,
                                      gpointer user_data) {
  g_autoptr(GError) error = nullptr;
  g_autoptr(GVariant) reply = g_dbus_connection_call_finish(
      G_DBUS_CONNECTION(source), result, &error);
  g_autofree gchar *uris = reply != nullptr ? paths_to_uri_list(reply) : nullptr;

  // The key is this drop's own, so its files stand even if it was superseded.
  if (uris != nullptr && uris[0] != '\0' && pending->view_alive) {
    send_drop(pending->channel, "performOperation_linux", uris, pending->x,
              pending->y);
    finish_pending(TRUE);
    return;
  }
  g_warning("desktop_drop: portal transfer gave no files (%s), "
            "asking for the URI list",
            error != nullptr ? error->message : "empty");
  pending_fallback();
}

static void on_session_bus(GObject *source, GAsyncResult *result,
                           gpointer user_data) {
  auto *key = static_cast<gchar *>(user_data);
  g_autoptr(GError) error = nullptr;
  g_autoptr(GDBusConnection) bus = g_bus_get_finish(result, &error);
  if (bus == nullptr) {
    g_warning("desktop_drop: no session bus for the portal (%s)",
              error->message);
    g_free(key);
    pending_fallback();
    return;
  }
  g_dbus_connection_call(
      bus, "org.freedesktop.portal.Documents",
      "/org/freedesktop/portal/documents",
      "org.freedesktop.portal.FileTransfer", "RetrieveFiles",
      g_variant_new("(s@a{sv})", key,
                    g_variant_new_array(G_VARIANT_TYPE("{sv}"), nullptr, 0)),
      G_VARIANT_TYPE("(as)"), G_DBUS_CALL_FLAGS_NONE, kPortalTimeoutMs,
      nullptr, on_portal_files_retrieved, nullptr);
  g_free(key);
}

void on_drag_data_received(GtkWidget *widget, GdkDragContext *drag_context,
                           gint x, gint y, GtkSelectionData *sdata, guint info,
                           guint time, gpointer user_data) {
  auto *channel = static_cast<FlMethodChannel *>(user_data);

  // Selection data is not guaranteed to be NUL-terminated.
  gint length = gtk_selection_data_get_length(sdata);

  // The fallback's answer for the pending drop: delivered only while that
  // drop is still the latest, since the selection may already be a newer
  // drag's.
  if (pending != nullptr && pending->awaiting_fallback &&
      pending->drag_context == drag_context) {
    gboolean deliver = length >= 0 && pending_is_current();
    if (deliver) {
      g_autofree gchar *uris = g_strndup(
          reinterpret_cast<const gchar *>(gtk_selection_data_get_data(sdata)),
          length);
      send_drop(pending->channel, "performOperation_linux", uris, pending->x,
                pending->y);
    }
    finish_pending(deliver);
    return;
  }

  if (length < 0) {
    gtk_drag_finish(drag_context, FALSE, FALSE, time);
    return;
  }
  g_autofree gchar *payload = g_strndup(
      reinterpret_cast<const gchar *>(gtk_selection_data_get_data(sdata)), length);

  // The portal target carries a one-time transfer key instead of URIs; the
  // drop stays open until the portal has answered.
  g_autofree gchar *target_name = gdk_atom_name(gtk_selection_data_get_target(sdata));
  if (target_name != nullptr && strcmp(target_name, kPortalTarget) == 0) {
    start_pending(widget, drag_context, channel, x, y, time);
    g_strstrip(payload);
    if (payload[0] == '\0' || !g_utf8_validate(payload, -1, nullptr)) {
      pending_fallback();
      return;
    }
    g_bus_get(G_BUS_TYPE_SESSION, nullptr, on_session_bus, g_strdup(payload));
    return;
  }

  send_drop(channel, "performOperation_linux", payload, x, y);
  gtk_drag_finish(drag_context, TRUE, FALSE, time);
}

static gboolean on_drag_drop(GtkWidget *widget, GdkDragContext *drag_context,
                             gint x, gint y, guint time, gpointer user_data) {
  // One drop at a time; this one is the current drag's, so it is ended here.
  if (pending != nullptr) {
    gtk_drag_finish(drag_context, FALSE, FALSE, time);
    return TRUE;
  }
  GdkAtom target = gtk_drag_dest_find_target(widget, drag_context, nullptr);
  if (target == GDK_NONE) {
    gtk_drag_finish(drag_context, FALSE, FALSE, time);
    return TRUE;
  }
  gtk_drag_get_data(widget, drag_context, target, time);
  return TRUE;
}

static gboolean on_drag_motion(GtkWidget *widget, GdkDragContext *drag_context,
                               gint x, gint y, guint time, gpointer user_data) {
  motion_context = drag_context;
  // Motion after a drop is always a newer drag; refuse it while the drop is
  // pending, and tell Dart nothing about it.
  if (pending != nullptr) {
    if (pending->generation == drag_generation) {
      drag_generation++;
    }
    gdk_drag_status(drag_context, static_cast<GdkDragAction>(0), time);
    return TRUE;
  }

  if (ignoreNext) {
    ignoreNext = FALSE;
    return TRUE;
  }

  auto *channel = static_cast<FlMethodChannel *>(user_data);
  double point[] = {double(x), double(y)};
  g_autoptr(FlValue) args = fl_value_new_float_list(point, 2);
  fl_method_channel_invoke_method(channel, "updated", args,
                                  nullptr, nullptr, nullptr);
  return TRUE;
}

void on_drag_leave(GtkWidget *widget, GdkDragContext *drag_context, guint time, gpointer user_data) {
  auto *channel = static_cast<FlMethodChannel *>(user_data);
  fl_method_channel_invoke_method(channel, "exited", nullptr,
                                  nullptr, nullptr, nullptr);
}

// Called when a method call is received from Flutter.
static void desktop_drop_plugin_handle_method_call(
    DesktopDropPlugin *self,
    FlMethodCall *method_call) {
  fl_method_call_respond_not_implemented(method_call, nullptr);
}

static void desktop_drop_plugin_dispose(GObject *object) {
  G_OBJECT_CLASS(desktop_drop_plugin_parent_class)->dispose(object);
}

static void desktop_drop_plugin_class_init(DesktopDropPluginClass *klass) {
  G_OBJECT_CLASS(klass)->dispose = desktop_drop_plugin_dispose;
}

static void desktop_drop_plugin_init(DesktopDropPlugin *self) {
  const char * desktopEnv = getenv("XDG_CURRENT_DESKTOP");
  if (desktopEnv) {
    const char * lowercaseDesktopEnv = g_ascii_strdown(desktopEnv, -1);

    if (strcmp(lowercaseDesktopEnv, "kde") == 0 || strcmp(lowercaseDesktopEnv, "plasma") == 0) {
        isKDE = TRUE;
    }
  }
}

static gboolean on_focus_in_event(GtkWidget *widget, GdkEventFocus *event, gpointer user_data) {
  if (isKDE) {
    ignoreNext = TRUE;
  }
  return FALSE;
}

static void method_call_cb(FlMethodChannel *channel, FlMethodCall *method_call,
                           gpointer user_data) {
  DesktopDropPlugin *plugin = DESKTOP_DROP_PLUGIN(user_data);
  desktop_drop_plugin_handle_method_call(plugin, method_call);
}

void desktop_drop_plugin_register_with_registrar(FlPluginRegistrar *registrar) {
  DesktopDropPlugin *plugin = DESKTOP_DROP_PLUGIN(
      g_object_new(desktop_drop_plugin_get_type(), nullptr));

  auto *fl_view = fl_plugin_registrar_get_view(registrar);
  // Register portal file transfer target FIRST (highest priority)
  // then STRING, then URI targets
  static GtkTargetEntry entries[] = {
      {strdup(kPortalTarget), GTK_TARGET_OTHER_APP, 0},
      {strdup("STRING"), GTK_TARGET_OTHER_APP, 0}
  };
  // No default drop handling: GTK would finish the drop the moment the
  // portal key arrives, and the source may end its transfer right then.
  gtk_drag_dest_set(GTK_WIDGET(fl_view),
                    static_cast<GtkDestDefaults>(GTK_DEST_DEFAULT_MOTION |
                                                 GTK_DEST_DEFAULT_HIGHLIGHT),
                    entries, 2, GDK_ACTION_COPY);
  gtk_drag_dest_add_uri_targets(GTK_WIDGET(fl_view));

  g_autoptr(FlStandardMethodCodec) codec = fl_standard_method_codec_new();
  FlMethodChannel *channel =
      fl_method_channel_new(fl_plugin_registrar_get_messenger(registrar),
                            "desktop_drop",
                            FL_METHOD_CODEC(codec));
  fl_method_channel_set_method_call_handler(channel, method_call_cb,
                                            g_object_ref(plugin),
                                            g_object_unref);

  g_signal_connect(fl_view, "drag-motion",
                   G_CALLBACK(on_drag_motion), channel);
  g_signal_connect(GTK_WIDGET(fl_view), "drag-drop",
                   G_CALLBACK(on_drag_drop), channel);
  g_signal_connect(GTK_WIDGET(fl_view), "drag-data-received",
                   G_CALLBACK(on_drag_data_received), channel);
  g_signal_connect(GTK_WIDGET(fl_view), "drag-leave",
                   G_CALLBACK(on_drag_leave), channel);
  g_signal_connect(fl_view, "focus-in-event",
                   G_CALLBACK(on_focus_in_event), nullptr);

  g_object_unref(plugin);
}
