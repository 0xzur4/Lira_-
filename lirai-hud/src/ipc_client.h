#pragma once

#include <QAbstractListModel>
#include <QByteArray>
#include <QElapsedTimer>
#include <QJsonObject>
#include <QLocalSocket>
#include <QObject>
#include <QPointF>
#include <QString>
#include <QTimer>
#include <QVariantList>
#include <QVariantMap>
#include <QVector>

namespace lirai {

class ThemeModel;

struct LiveActionStepItem {
    QString stepId;
    int stepIndex{0};
    int controlTier{1}; // 0 = Snapshot, 1 = OS API, 2 = AT-SPI2, 3 = Visual Mouse libei
    QString toolName;
    int ringLevel{1};
    QString summary;
    QString status{QStringLiteral("running")}; // "done" | "running" | "failed" | "paused"
    int latencyMs{0};
    bool isSnapshot{false};
};

class LiveStepsModel final : public QAbstractListModel {
    Q_OBJECT
    Q_PROPERTY(int count READ rowCount NOTIFY countChanged)

public:
    enum Roles {
        StepIdRole = Qt::UserRole + 1,
        StepIndexRole,
        ControlTierRole,
        ToolNameRole,
        RingLevelRole,
        SummaryRole,
        StatusRole,
        LatencyMsRole,
        IsSnapshotRole
    };

    explicit LiveStepsModel(QObject *parent = nullptr);

    [[nodiscard]] int rowCount(const QModelIndex &parent = QModelIndex()) const override;
    [[nodiscard]] QVariant data(const QModelIndex &index, int role = Qt::DisplayRole) const override;
    [[nodiscard]] QHash<int, QByteArray> roleNames() const override;

    void upsertStep(const LiveActionStepItem &step);
    void setSteps(const QVector<LiveActionStepItem> &steps);
    void clear();

signals:
    void countChanged();

private:
    static constexpr int kMaxRetainedSteps = 64;
    QVector<LiveActionStepItem> steps_;
};

/**
 * Lightweight length-prefixed (4-byte BE u32 + JSON) QLocalSocket channel
 * with bounded exponential backoff auto-reconnect.
 */
class SocketChannel final : public QObject {
    Q_OBJECT

public:
    explicit SocketChannel(QString channelName, QString socketPath, QObject *parent = nullptr);

    [[nodiscard]] bool isConnected() const noexcept;
    [[nodiscard]] const QString &channelName() const noexcept { return channelName_; }
    [[nodiscard]] const QString &socketPath() const noexcept { return socketPath_; }

    void start();
    void setReconnectEnabled(bool enabled);
    void reconnectNow();
    bool sendJson(const QJsonObject &payload);

signals:
    void connectedChanged(bool connected);
    void frameReceived(const QJsonObject &frame);

private slots:
    void attemptConnect();
    void handleConnected();
    void handleDisconnected();
    void handleError(QLocalSocket::LocalSocketError socketError);
    void handleReadyRead();

private:
    static constexpr quint32 kMaxFrameBytes = 8u * 1024u * 1024u; // 8 MiB cap matching lirai_proto::MAX_FRAME_SIZE
    static constexpr int kInitialBackoffMs = 250;
    static constexpr int kMaxBackoffMs = 10000;

    void scheduleReconnect();

    QString channelName_;
    QString socketPath_;
    QLocalSocket socket_;
    QTimer reconnectTimer_;
    QByteArray readBuffer_;
    int backoffMs_{kInitialBackoffMs};
    bool reconnectEnabled_{true};
    bool connected_{false};
};

/**
 * Unified IPC bridge connecting lirai-hud to:
 *  - $XDG_RUNTIME_DIR/lirai/brain.sock
 *  - $XDG_RUNTIME_DIR/lirai/core.sock
 *  - $XDG_RUNTIME_DIR/lirai/voice.sock
 *  - /run/lirai-sys/priv.sock
 */
class IpcClient final : public QObject {
    Q_OBJECT

    Q_PROPERTY(bool aiEnabled READ aiEnabled NOTIFY aiEnabledChanged)
    Q_PROPERTY(QString aiModeState READ aiModeState NOTIFY aiModeStateChanged)
    Q_PROPERTY(QString activeModelName READ activeModelName NOTIFY activeModelNameChanged)
    Q_PROPERTY(bool brainConnected READ brainConnected NOTIFY brainConnectedChanged)
    Q_PROPERTY(QString securityProfile READ securityProfile NOTIFY securityProfileChanged)
    Q_PROPERTY(QString ramUsageLabel READ ramUsageLabel NOTIFY ramUsageLabelChanged)
    Q_PROPERTY(QString voiceState READ voiceState NOTIFY voiceStateChanged)
    Q_PROPERTY(QString voiceTranscript READ voiceTranscript NOTIFY voiceTranscriptChanged)
    Q_PROPERTY(QVariantList audioLevels READ audioLevels NOTIFY audioLevelsChanged)
    Q_PROPERTY(QString currentSessionId READ currentSessionId NOTIFY currentSessionIdChanged)
    Q_PROPERTY(LiveStepsModel* liveStepsModel READ liveStepsModel CONSTANT)
    Q_PROPERTY(bool cursorAuraActive READ cursorAuraActive NOTIFY cursorAuraActiveChanged)
    Q_PROPERTY(double cursorX READ cursorX NOTIFY cursorXChanged)
    Q_PROPERTY(double cursorY READ cursorY NOTIFY cursorYChanged)
    Q_PROPERTY(QVariantMap clarificationBox READ clarificationBox NOTIFY clarificationBoxChanged)
    Q_PROPERTY(QVariantMap pendingPermission READ pendingPermission NOTIFY pendingPermissionChanged)
    Q_PROPERTY(QVariantMap sentinelAlert READ sentinelAlert NOTIFY sentinelAlertChanged)

    // Supporting HUD interaction & status properties
    Q_PROPERTY(bool textInputActive READ textInputActive WRITE setTextInputActive NOTIFY textInputActiveChanged)
    Q_PROPERTY(QString tier3State READ tier3State NOTIFY tier3StateChanged)
    Q_PROPERTY(bool sessionPaused READ sessionPaused NOTIFY sessionPausedChanged)
    Q_PROPERTY(bool undoAvailable READ undoAvailable NOTIFY undoAvailableChanged)
    Q_PROPERTY(bool creatorYieldActive READ creatorYieldActive NOTIFY creatorYieldActiveChanged)
    Q_PROPERTY(bool hasActiveModal READ hasActiveModal NOTIFY hasActiveModalChanged)
    Q_PROPERTY(bool cursorOverlayVisible READ cursorOverlayVisible NOTIFY cursorOverlayVisibleChanged)
    Q_PROPERTY(bool isLiveIso READ isLiveIso CONSTANT)

public:
    explicit IpcClient(ThemeModel *themeModel, QObject *parent = nullptr);

    void start();

    // Property getters
    [[nodiscard]] bool aiEnabled() const noexcept { return aiEnabled_; }
    [[nodiscard]] QString aiModeState() const noexcept { return aiModeState_; }
    [[nodiscard]] QString activeModelName() const noexcept { return activeModelName_; }
    [[nodiscard]] bool brainConnected() const noexcept { return brainConnected_; }
    [[nodiscard]] QString securityProfile() const noexcept { return securityProfile_; }
    [[nodiscard]] QString ramUsageLabel() const noexcept { return ramUsageLabel_; }
    [[nodiscard]] QString voiceState() const noexcept { return voiceState_; }
    [[nodiscard]] QString voiceTranscript() const noexcept { return voiceTranscript_; }
    [[nodiscard]] QVariantList audioLevels() const noexcept { return audioLevels_; }
    [[nodiscard]] QString currentSessionId() const noexcept { return currentSessionId_; }
    [[nodiscard]] LiveStepsModel *liveStepsModel() noexcept { return &liveStepsModel_; }
    [[nodiscard]] bool cursorAuraActive() const noexcept { return cursorAuraActive_; }
    [[nodiscard]] double cursorX() const noexcept { return cursorX_; }
    [[nodiscard]] double cursorY() const noexcept { return cursorY_; }
    [[nodiscard]] QVariantMap clarificationBox() const noexcept { return clarificationBox_; }
    [[nodiscard]] QVariantMap pendingPermission() const noexcept { return pendingPermission_; }
    [[nodiscard]] QVariantMap sentinelAlert() const noexcept { return sentinelAlert_; }

    [[nodiscard]] bool textInputActive() const noexcept { return textInputActive_; }
    void setTextInputActive(bool active);
    [[nodiscard]] QString tier3State() const noexcept { return tier3State_; }
    [[nodiscard]] bool sessionPaused() const noexcept { return sessionPaused_; }
    [[nodiscard]] bool undoAvailable() const noexcept { return undoAvailable_; }
    [[nodiscard]] bool creatorYieldActive() const noexcept { return creatorYieldActive_; }
    [[nodiscard]] bool hasActiveModal() const noexcept;
    [[nodiscard]] bool cursorOverlayVisible() const noexcept;
    [[nodiscard]] bool isLiveIso() const noexcept { return isLiveIso_; }

    // C++-only physical pointer event hooks installed on PermissionDialog QQuickWindow.
    // Not Q_INVOKABLE so scripts/QML cannot spoof physical human confirmation.
    void recordPhysicalPointerPress(const QPointF &pos);
    void recordPhysicalPointerRelease(const QPointF &pos);

    // QML Invokables
    Q_INVOKABLE void toggleAiMode();
    Q_INVOKABLE void openStudioUi(const QString &tabName);
    Q_INVOKABLE void triggerLastUndo();
    Q_INVOKABLE void pauseSession();
    Q_INVOKABLE void humanTakeOver();
    Q_INVOKABLE void approveRing3WithPhysicalClick(const QString &requestId);
    Q_INVOKABLE void denyRing3(const QString &requestId);
    Q_INVOKABLE void switchSecurityProfile(const QString &profile);
    Q_INVOKABLE void submitTextIntent(const QString &text);
    Q_INVOKABLE void launchDockApp(const QString &appId);
    Q_INVOKABLE void launchInstaller();
    Q_INVOKABLE void dismissSentinelAlert(const QString &alertId);
    Q_INVOKABLE void toggleTextIntentBar();
    Q_INVOKABLE void dismissClarification();

signals:
    void aiEnabledChanged();
    void aiModeStateChanged();
    void activeModelNameChanged();
    void brainConnectedChanged();
    void securityProfileChanged();
    void ramUsageLabelChanged();
    void voiceStateChanged();
    void voiceTranscriptChanged();
    void audioLevelsChanged();
    void currentSessionIdChanged();
    void cursorAuraActiveChanged();
    void cursorXChanged();
    void cursorYChanged();
    void clarificationBoxChanged();
    void pendingPermissionChanged();
    void sentinelAlertChanged();

    void textInputActiveChanged();
    void tier3StateChanged();
    void sessionPausedChanged();
    void undoAvailableChanged();
    void creatorYieldActiveChanged();
    void hasActiveModalChanged();
    void cursorOverlayVisibleChanged();
    void focusTextIntentRequested();
    void ring3Feedback(const QString &message, bool rejected);

private slots:
    void onBrainConnectedChanged(bool connected);
    void onBrainFrame(const QJsonObject &frame);
    void onCoreFrame(const QJsonObject &frame);
    void onVoiceFrame(const QJsonObject &frame);
    void onPrivFrame(const QJsonObject &frame);
    void refreshLocalRamUsage();
    void tickPermissionCountdown();

private:
    static QString resolveRuntimeSocketPath(const QString &socketFileName);
    static QString resolvePrivilegedSocketPath();

    void dispatchCommonHudEvent(const QJsonObject &frame);
    void applyAiModeState(const QString &modeState, bool enabled);
    void applySecurityProfile(const QString &profile);
    void applyRing3Prompt(const QJsonObject &payload);
    void applySentinelAlert(const QJsonObject &payload);
    void applyClarificationPayload(const QJsonObject &payload);
    void clearPendingPermission();

    [[nodiscard]] bool consumeVerifiedPhysicalClick();
    void loadStartupAiModeFromEnv();
    static QString resolvePureOsMarkerPath();
    static void syncPureOsMarkerFile(bool aiEnabled);

    ThemeModel *themeModel_{nullptr};
    SocketChannel *brainChannel_{nullptr};
    SocketChannel *coreChannel_{nullptr};
    SocketChannel *voiceChannel_{nullptr};
    SocketChannel *privChannel_{nullptr};

    QTimer ramPollTimer_;
    QTimer permissionTtlTimer_;

    // Physical click verification state (anti-automation guard for Ring 3)
    QElapsedTimer pressTimer_;
    QElapsedTimer releaseTimer_;
    QPointF lastPressPos_;
    bool hasPhysicalPress_{false};
    bool hasVerifiedPhysicalRelease_{false};
    QString awaitingNonceRequestId_;
    QString awaitingNonceSessionId_;
    bool pendingSecLabNetAudit_{false};
    QString lastDismissedAlertId_;

    // Live reactive HUD state
    bool aiEnabled_{true};
    QString aiModeState_{QStringLiteral("Enabled")}; // "Enabled" | "DisabledPureOs" | "Sleeping"
    QString activeModelName_{QStringLiteral("Qwen3-4B")};
    bool brainConnected_{false};
    QString securityProfile_{QStringLiteral("daily")}; // "daily" | "seclab_standard" | "seclab_netaudit"
    QString ramUsageLabel_{QStringLiteral("RAM --/--G")};
    QString voiceState_{QStringLiteral("idle")};
    QString voiceTranscript_;
    QVariantList audioLevels_{0.12, 0.24, 0.42, 0.30, 0.18, 0.14};
    QString currentSessionId_;
    QString lastUndoableSessionId_;
    LiveStepsModel liveStepsModel_;
    bool cursorAuraActive_{false};
    double cursorX_{0.0};
    double cursorY_{0.0};
    QVariantMap clarificationBox_;
    QVariantMap pendingPermission_;
    QVariantMap sentinelAlert_;

    bool textInputActive_{false};
    QString tier3State_{QStringLiteral("Siaga")};
    bool sessionPaused_{false};
    bool undoAvailable_{false};
    bool creatorYieldActive_{false};
    bool daemonProvidedRam_{false};
    bool isLiveIso_{false};
};

} // namespace lirai
