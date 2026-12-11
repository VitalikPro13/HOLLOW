import Flutter
import UIKit

/// The app's one window scene. FlutterSceneDelegate hands every scene event to
/// the engine and plugins (app_links takes hollow:// links from here); this
/// puts AppDelegate's one FlutterViewController in the scene's window and keeps
/// the app switcher cover, which belongs to that window.
class SceneDelegate: FlutterSceneDelegate {
  private var app: AppDelegate? { UIApplication.shared.delegate as? AppDelegate }

  // The window exists before super runs, so Flutter finds the engine and gives
  // its plugins this connection's options (a link that launched the app).
  override func scene(
    _ scene: UIScene, willConnectTo session: UISceneSession,
    options connectionOptions: UIScene.ConnectionOptions
  ) {
    if let windowScene = scene as? UIWindowScene, let app {
      let window = UIWindow(windowScene: windowScene)
      window.rootViewController = app.flutterController
      self.window = window
      window.makeKeyAndVisible()
    } else {
      NSLog("[HOLLOW-SCENE] no AppDelegate or window scene: the scene stays empty")
    }
    super.scene(scene, willConnectTo: session, options: connectionOptions)
  }

  // The controller outlives the scene (AppDelegate keeps it); the next scene's
  // window takes it again. Its cover goes with the window.
  override func sceneDidDisconnect(_ scene: UIScene) {
    super.sceneDidDisconnect(scene)
    app?.uncover()
    window?.rootViewController = nil
    window = nil
  }

  override func sceneWillResignActive(_ scene: UIScene) {
    app?.coverIfAsked(window)
    super.sceneWillResignActive(scene)
  }

  // Again on the way out: a scene that never became active (a permission
  // sheet at launch) resigns nothing, and the switcher picture follows this.
  override func sceneDidEnterBackground(_ scene: UIScene) {
    app?.coverIfAsked(window)
    super.sceneDidEnterBackground(scene)
  }

  override func sceneDidBecomeActive(_ scene: UIScene) {
    super.sceneDidBecomeActive(scene)
    app?.uncover()
  }
}
