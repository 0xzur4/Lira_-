#include "ipc_client.h"
#include "theme_model.h"

#include <KWindowEffects>
#include <LayerShellQt/Shell>
#include <LayerShellQt/Window>

#include <QGuiApplication>
#include <QInputDevice>
#include <QLoggingCategory>
#include <QMargins>
#include <QMouseEvent>
#include <QPlatformSurfaceEvent>
#include <QPointingDevice>
#include <QQmlComponent>
#include <QQmlContext>
#include <QQmlEngine>
#include <QQuickStyle>
#include <QQuickWindow>
#include <QRegion>
#include <QSocketNotifier>
#include <QSurfaceFormat>
#include <QUrl>

#include <array>
#include <csignal>
#include <memory>

#ifdef Q_OS_UNIX
#include <sys/socket.h>
#include <unistd.h>
#endif

namespace {

Q_LOGGING_CATEGORY(lcHudMain, "lirai.hud.main")

struct HudSurfaceSpec {
    QString qmlUrl;
    QString scope;
    LayerShellQt::Window::Anchors anchors;
    LayerShellQt::Window::Layer layer;
    int32_t exclusiveZone{0};
    QMargins margins{0, 0, 0, 0};
    LayerShellQt::Window::KeyboardInteractivity keyboardInteractivity{
        LayerShellQt::Window::KeyboardInteractivityNone};
    bool enableBlur{true};
    bool clickThrough{false};
    bool observePhysicalClicks{false};
};

class HudSurfaceController final : public QObject {
public:
    HudSurfaceController(QQuickWindow *window,
                         HudSurfaceSpec spec,
                         lirai::ThemeModel *theme,
                         lirai::IpcClient *ipc,
                         QObject *parent = nullptr)
        : QObject(parent),
          window_(window),
          spec_(std::move(spec)),
          theme_(theme),
          ipc_(ipc) {
        window_->installEventFilter(this);
        configureWindowFlags();
        applyAll();
    }

    void setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivity mode) {
        spec_.keyboardInteractivity = mode;
        if (auto *layerWin = LayerShellQt::Window::get(window_)) {
            layerWin->setKeyboardInteractivity(mode);
        }
    }

    void updateBlur(bool enabled) {
        if (!spec_.enableBlur || spec_.clickThrough) {
            KWindowEffects::enableBlurBehind(window_, false);
            return;
        }
        KWindowEffects::enableBlurBehind(window_, enabled);
    }

    void configureWindowFlags() {
        window_->setColor(Qt::transparent);

        Qt::WindowFlags flags = Qt::FramelessWindowHint;
        if (spec_.clickThrough) {
            flags |= Qt::WindowTransparentForInput | Qt::WindowDoesNotAcceptFocus;
        } else if (spec_.keyboardInteractivity == LayerShellQt::Window::KeyboardInteractivityNone) {
            flags |= Qt::WindowDoesNotAcceptFocus;
        }
        window_->setFlags(flags);
    }

    void applyAll() {
        if (auto *layerWin = LayerShellQt::Window::get(window_)) {
            layerWin->setScope(spec_.scope);
            layerWin->setLayer(spec_.layer);
            layerWin->setAnchors(spec_.anchors);
            layerWin->setExclusiveZone(spec_.exclusiveZone);
            layerWin->setMargins(spec_.margins);
            layerWin->setKeyboardInteractivity(spec_.keyboardInteractivity);
        }

        if (spec_.clickThrough) {
            // Explicit empty QRegion mask + WindowTransparentForInput gives 100% Wayland click-through.
            window_->setMask(QRegion());
            KWindowEffects::enableBlurBehind(window_, false);
        } else {
            updateBlur(theme_->blurEnabled());
        }
    }

protected:
    static bool isPhysicalPointerDevice(const QMouseEvent *me) {
        if (me == nullptr) {
            return false;
        }
        const QPointingDevice *dev = me->pointingDevice();
        if (dev == nullptr) {
            return false;
        }
        const auto devType = dev->type();
        const bool physicalKind = (devType == QInputDevice::DeviceType::Mouse)
            || (devType == QInputDevice::DeviceType::TouchPad)
            || (devType == QInputDevice::DeviceType::TouchScreen)
            || (devType == QInputDevice::DeviceType::Stylus);
        if (!physicalKind) {
            return false;
        }
        const QString devName = dev->name();
        if (devName.contains(QStringLiteral("libei"), Qt::CaseInsensitive)
            || devName.contains(QStringLiteral("virtual"), Qt::CaseInsensitive)
            || devName.contains(QStringLiteral("eis"), Qt::CaseInsensitive)) {
            return false;
        }
        return true;
    }

    bool eventFilter(QObject *watched, QEvent *event) override {
        if (watched != window_) {
            return QObject::eventFilter(watched, event);
        }

        if (event->type() == QEvent::PlatformSurface) {
            auto *surfaceEvent = static_cast<QPlatformSurfaceEvent *>(event);
            if (surfaceEvent->surfaceEventType() == QPlatformSurfaceEvent::SurfaceCreated) {
                applyAll();
            }
        } else if (spec_.observePhysicalClicks && ipc_ != nullptr) {
            if (event->type() == QEvent::MouseButtonPress) {
                auto *me = static_cast<QMouseEvent *>(event);
                if (me->button() == Qt::LeftButton && isPhysicalPointerDevice(me)) {
                    ipc_->recordPhysicalPointerPress(me->position());
                }
            } else if (event->type() == QEvent::MouseButtonRelease) {
                auto *me = static_cast<QMouseEvent *>(event);
                if (me->button() == Qt::LeftButton && isPhysicalPointerDevice(me)) {
                    ipc_->recordPhysicalPointerRelease(me->position());
                }
            }
        }

        return QObject::eventFilter(watched, event);
    }

private:
    QQuickWindow *window_{nullptr};
    HudSurfaceSpec spec_;
    lirai::ThemeModel *theme_{nullptr};
    lirai::IpcClient *ipc_{nullptr};
};

QQuickWindow *loadHudWindow(QQmlEngine &engine, const QString &qmlUrl) {
    QQmlComponent component(&engine, QUrl(qmlUrl));
    if (component.isError()) {
        for (const QQmlError &err : component.errors()) {
            qCCritical(lcHudMain) << "QML load error in" << qmlUrl << ":" << err.toString();
        }
        return nullptr;
    }

    QObject *rootObj = component.create();
    auto *window = qobject_cast<QQuickWindow *>(rootObj);
    if (window == nullptr) {
        qCCritical(lcHudMain) << "Root element in" << qmlUrl << "must be a QQuickWindow / Window";
        delete rootObj;
        return nullptr;
    }
    return window;
}

#ifdef Q_OS_UNIX
int gSignalPipeFd[2] = {-1, -1};

void handleUsr1Signal(int /*sig*/) {
    constexpr char byte = 1;
    if (gSignalPipeFd[0] >= 0) {
        const ssize_t ignored = ::write(gSignalPipeFd[0], &byte, sizeof(byte));
        (void)ignored;
    }
}
#endif

} // namespace

int main(int argc, char *argv[]) {
    // Must be called before QGuiApplication so QtWayland binds zwlr_layer_shell_v1 cleanly on KWin
    // (kept for LayerShellQt < 6.6 compatibility; automatic in Plasma 6.6+).
#if defined(__GNUC__) || defined(__clang__)
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wdeprecated-declarations"
#endif
    LayerShellQt::Shell::useLayerShell();
#if defined(__GNUC__) || defined(__clang__)
#pragma GCC diagnostic pop
#endif

    QSurfaceFormat surfaceFormat;
    surfaceFormat.setAlphaBufferSize(8);
    surfaceFormat.setSwapBehavior(QSurfaceFormat::DoubleBuffer);
    QSurfaceFormat::setDefaultFormat(surfaceFormat);

    QQuickStyle::setStyle(QStringLiteral("Basic"));

    QGuiApplication app(argc, argv);
    app.setApplicationName(QStringLiteral("lirai-hud"));
    app.setApplicationVersion(QStringLiteral(LIRAI_HUD_VERSION));
    app.setOrganizationName(QStringLiteral("LiraiOS"));
    app.setQuitOnLastWindowClosed(false);

    lirai::ThemeModel themeModel;
    lirai::IpcClient ipcClient(&themeModel);

    // Single shared QQmlEngine across all 7 surfaces keeps steady-state HUD RAM ~45-65 MB.
    QQmlEngine engine;
    engine.rootContext()->setContextProperty(QStringLiteral("theme"), &themeModel);
    engine.rootContext()->setContextProperty(QStringLiteral("ipcClient"), &ipcClient);

    using Anchor = LayerShellQt::Window::Anchor;
    using Anchors = LayerShellQt::Window::Anchors;
    using Layer = LayerShellQt::Window::Layer;
    using Kbd = LayerShellQt::Window::KeyboardInteractivity;

    const HudSurfaceSpec backdropSpec{
        .qmlUrl = QStringLiteral("qrc:/LiraiHud/qml/DesktopBackdrop.qml"),
        .scope = QStringLiteral("lirai-hud-backdrop"),
        .anchors = Anchors(Anchor::AnchorTop) | Anchor::AnchorBottom | Anchor::AnchorLeft | Anchor::AnchorRight,
        .layer = Layer::LayerBackground,
        .exclusiveZone = -1,
        .margins = QMargins(0, 0, 0, 0),
        .keyboardInteractivity = Kbd::KeyboardInteractivityNone,
        .enableBlur = false,
        .clickThrough = true,
        .observePhysicalClicks = false,
    };

    const HudSurfaceSpec topBarSpec{
        .qmlUrl = QStringLiteral("qrc:/LiraiHud/qml/TopStatusBar.qml"),
        .scope = QStringLiteral("lirai-hud-topbar"),
        .anchors = Anchors(Anchor::AnchorTop) | Anchor::AnchorLeft | Anchor::AnchorRight,
        .layer = Layer::LayerTop,
        .exclusiveZone = 38,
        .margins = QMargins(0, 0, 0, 0),
        .keyboardInteractivity = Kbd::KeyboardInteractivityNone,
        .enableBlur = true,
        .clickThrough = false,
        .observePhysicalClicks = false,
    };

    const HudSurfaceSpec dockSpec{
        .qmlUrl = QStringLiteral("qrc:/LiraiHud/qml/FloatingDock.qml"),
        .scope = QStringLiteral("lirai-hud-dock"),
        .anchors = Anchors(Anchor::AnchorBottom),
        .layer = Layer::LayerTop,
        .exclusiveZone = 0,
        .margins = QMargins(0, 0, 0, 10),
        .keyboardInteractivity = Kbd::KeyboardInteractivityNone,
        .enableBlur = true,
        .clickThrough = false,
        .observePhysicalClicks = false,
    };

    const HudSurfaceSpec voiceBarSpec{
        .qmlUrl = QStringLiteral("qrc:/LiraiHud/qml/VoiceIntentBar.qml"),
        .scope = QStringLiteral("lirai-hud-voice"),
        .anchors = Anchors(Anchor::AnchorBottom),
        .layer = Layer::LayerOverlay,
        .exclusiveZone = 0,
        .margins = QMargins(0, 0, 0, 82),
        .keyboardInteractivity = Kbd::KeyboardInteractivityOnDemand,
        .enableBlur = true,
        .clickThrough = false,
        .observePhysicalClicks = false,
    };

    const HudSurfaceSpec liveFeedSpec{
        .qmlUrl = QStringLiteral("qrc:/LiraiHud/qml/LiveActionFeed.qml"),
        .scope = QStringLiteral("lirai-hud-feed"),
        .anchors = Anchors(Anchor::AnchorRight) | Anchor::AnchorBottom,
        .layer = Layer::LayerTop,
        .exclusiveZone = 0,
        .margins = QMargins(0, 52, 16, 86),
        .keyboardInteractivity = Kbd::KeyboardInteractivityNone,
        .enableBlur = true,
        .clickThrough = false,
        .observePhysicalClicks = false,
    };

    const HudSurfaceSpec permissionSpec{
        .qmlUrl = QStringLiteral("qrc:/LiraiHud/qml/PermissionDialog.qml"),
        .scope = QStringLiteral("lirai-hud-permission"),
        .anchors = Anchors(Anchor::AnchorTop) | Anchor::AnchorBottom | Anchor::AnchorLeft | Anchor::AnchorRight,
        .layer = Layer::LayerOverlay,
        .exclusiveZone = -1,
        .margins = QMargins(0, 0, 0, 0),
        .keyboardInteractivity = Kbd::KeyboardInteractivityExclusive,
        .enableBlur = true,
        .clickThrough = false,
        .observePhysicalClicks = true,
    };

    const HudSurfaceSpec cursorAuraSpec{
        .qmlUrl = QStringLiteral("qrc:/LiraiHud/qml/CursorAuraEffect.qml"),
        .scope = QStringLiteral("lirai-hud-cursor-aura"),
        .anchors = Anchors(Anchor::AnchorTop) | Anchor::AnchorBottom | Anchor::AnchorLeft | Anchor::AnchorRight,
        .layer = Layer::LayerOverlay,
        .exclusiveZone = -1,
        .margins = QMargins(0, 0, 0, 0),
        .keyboardInteractivity = Kbd::KeyboardInteractivityNone,
        .enableBlur = false,
        .clickThrough = true,
        .observePhysicalClicks = false,
    };

    std::unique_ptr<QQuickWindow> backdropWindow(loadHudWindow(engine, backdropSpec.qmlUrl));
    std::unique_ptr<QQuickWindow> topBarWindow(loadHudWindow(engine, topBarSpec.qmlUrl));
    std::unique_ptr<QQuickWindow> dockWindow(loadHudWindow(engine, dockSpec.qmlUrl));
    std::unique_ptr<QQuickWindow> voiceWindow(loadHudWindow(engine, voiceBarSpec.qmlUrl));
    std::unique_ptr<QQuickWindow> feedWindow(loadHudWindow(engine, liveFeedSpec.qmlUrl));
    std::unique_ptr<QQuickWindow> permissionWindow(loadHudWindow(engine, permissionSpec.qmlUrl));
    std::unique_ptr<QQuickWindow> cursorAuraWindow(loadHudWindow(engine, cursorAuraSpec.qmlUrl));

    if (!backdropWindow || !topBarWindow || !dockWindow || !voiceWindow || !feedWindow || !permissionWindow || !cursorAuraWindow) {
        qCCritical(lcHudMain) << "Failed to initialize one or more Lirai HUD Wayland surfaces";
        return 1;
    }

    auto *backdropCtrl = new HudSurfaceController(backdropWindow.get(), backdropSpec, &themeModel, &ipcClient, &app);
    (void)backdropCtrl;
    auto *topBarCtrl = new HudSurfaceController(topBarWindow.get(), topBarSpec, &themeModel, &ipcClient, &app);
    auto *dockCtrl = new HudSurfaceController(dockWindow.get(), dockSpec, &themeModel, &ipcClient, &app);
    auto *voiceCtrl = new HudSurfaceController(voiceWindow.get(), voiceBarSpec, &themeModel, &ipcClient, &app);
    auto *feedCtrl = new HudSurfaceController(feedWindow.get(), liveFeedSpec, &themeModel, &ipcClient, &app);
    auto *permissionCtrl = new HudSurfaceController(permissionWindow.get(), permissionSpec, &themeModel, &ipcClient, &app);
    auto *cursorAuraCtrl = new HudSurfaceController(cursorAuraWindow.get(), cursorAuraSpec, &themeModel, &ipcClient, &app);

    const std::array<HudSurfaceController *, 5> glassControllers{
        topBarCtrl, dockCtrl, voiceCtrl, feedCtrl, permissionCtrl};

    // Sync Creator Auto-Yield blur toggle dynamically across all glass HUD surfaces.
    QObject::connect(&themeModel, &lirai::ThemeModel::blurEnabledChanged, &app, [&]() {
        const bool enabled = themeModel.blurEnabled();
        for (HudSurfaceController *ctrl : glassControllers) {
            ctrl->updateBlur(enabled);
        }
    });

    // Show DesktopBackdrop, TopBar & FloatingDock immediately (always-on even in Pure OS Mode).
    backdropWindow->show();
    topBarWindow->show();
    dockWindow->show();

    // Dynamic visibility for VoiceIntentBar (hidden cleanly in Pure OS Mode unless text input triggered).
    const auto syncVoiceVisibility = [&]() {
        const bool shouldShow = ipcClient.aiEnabled() || ipcClient.textInputActive();
        voiceCtrl->setKeyboardInteractivity(
            ipcClient.textInputActive() ? Kbd::KeyboardInteractivityOnDemand : Kbd::KeyboardInteractivityNone);
        if (shouldShow) {
            voiceCtrl->applyAll();
            voiceWindow->show();
            if (ipcClient.textInputActive()) {
                voiceWindow->requestActivate();
            }
        } else {
            voiceWindow->hide();
        }
    };
    QObject::connect(&ipcClient, &lirai::IpcClient::aiEnabledChanged, &app, syncVoiceVisibility);
    QObject::connect(&ipcClient, &lirai::IpcClient::textInputActiveChanged, &app, syncVoiceVisibility);
    QObject::connect(&ipcClient, &lirai::IpcClient::focusTextIntentRequested, &app, syncVoiceVisibility);
    syncVoiceVisibility();

    // Dynamic visibility for LiveActionFeed (visible whenever a session has active/recent steps).
    const auto syncFeedVisibility = [&]() {
        const bool shouldShow = ipcClient.liveStepsModel()->rowCount() > 0 || !ipcClient.currentSessionId().isEmpty();
        if (shouldShow) {
            feedCtrl->applyAll();
            feedWindow->show();
        } else {
            feedWindow->hide();
        }
    };
    QObject::connect(ipcClient.liveStepsModel(), &lirai::LiveStepsModel::countChanged, &app, syncFeedVisibility);
    QObject::connect(&ipcClient, &lirai::IpcClient::currentSessionIdChanged, &app, syncFeedVisibility);
    syncFeedVisibility();

    // Dynamic visibility for Ring 3 PermissionDialog / Sentinel critical modal.
    const auto syncPermissionVisibility = [&]() {
        if (ipcClient.hasActiveModal()) {
            permissionCtrl->applyAll();
            permissionWindow->show();
            permissionWindow->raise();
            permissionWindow->requestActivate();
        } else {
            permissionWindow->hide();
        }
    };
    QObject::connect(&ipcClient, &lirai::IpcClient::hasActiveModalChanged, &app, syncPermissionVisibility);
    syncPermissionVisibility();

    // Dynamic visibility for click-through fullscreen CursorAuraEffect (empty QRegion mask).
    const auto syncCursorAuraVisibility = [&]() {
        if (ipcClient.cursorOverlayVisible()) {
            cursorAuraCtrl->applyAll();
            cursorAuraWindow->show();
        } else {
            cursorAuraWindow->hide();
        }
    };
    QObject::connect(&ipcClient, &lirai::IpcClient::cursorOverlayVisibleChanged, &app, syncCursorAuraVisibility);
    syncCursorAuraVisibility();

#ifdef Q_OS_UNIX
    // SIGUSR1 triggered by KWin Super+Space global shortcut toggles VoiceIntentBar text fallback.
    if (::socketpair(AF_UNIX, SOCK_STREAM, 0, gSignalPipeFd) == 0) {
        std::signal(SIGUSR1, handleUsr1Signal);
        auto *sigNotifier = new QSocketNotifier(gSignalPipeFd[1], QSocketNotifier::Read, &app);
        QObject::connect(sigNotifier, &QSocketNotifier::activated, &app, [&]() {
            char tmp = 0;
            const ssize_t ignored = ::read(gSignalPipeFd[1], &tmp, sizeof(tmp));
            (void)ignored;
            ipcClient.toggleTextIntentBar();
        });
    }
#endif

    ipcClient.start();
    return app.exec();
}
