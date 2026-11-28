#include "ipc_client.h"
#include "theme_model.h"

#include <QDateTime>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonParseError>
#include <QLoggingCategory>
#include <QProcess>
#include <QTextStream>
#include <QtEndian>

#include <algorithm>
#include <cmath>
#include <memory>

#ifdef Q_OS_UNIX
#include <unistd.h>
#endif

namespace lirai {

namespace {

Q_LOGGING_CATEGORY(lcHudIpc, "lirai.hud.ipc")

QString jsonString(const QJsonObject &obj, const QString &camel, const QString &snake, const QString &fallback = {}) {
    if (obj.contains(camel) && obj.value(camel).isString()) {
        return obj.value(camel).toString();
    }
    if (obj.contains(snake) && obj.value(snake).isString()) {
        return obj.value(snake).toString();
    }
    return fallback;
}

int jsonInt(const QJsonObject &obj, const QString &camel, const QString &snake, int fallback = 0) {
    if (obj.contains(camel) && obj.value(camel).isDouble()) {
        return obj.value(camel).toInt(fallback);
    }
    if (obj.contains(snake) && obj.value(snake).isDouble()) {
        return obj.value(snake).toInt(fallback);
    }
    return fallback;
}

double jsonDouble(const QJsonObject &obj, const QString &camel, const QString &snake, double fallback = 0.0) {
    if (obj.contains(camel) && obj.value(camel).isDouble()) {
        return obj.value(camel).toDouble(fallback);
    }
    if (obj.contains(snake) && obj.value(snake).isDouble()) {
        return obj.value(snake).toDouble(fallback);
    }
    return fallback;
}

bool jsonBool(const QJsonObject &obj, const QString &camel, const QString &snake, bool fallback = false) {
    if (obj.contains(camel) && obj.value(camel).isBool()) {
        return obj.value(camel).toBool(fallback);
    }
    if (obj.contains(snake) && obj.value(snake).isBool()) {
        return obj.value(snake).toBool(fallback);
    }
    return fallback;
}

QStringList jsonStringList(const QJsonObject &obj, const QString &camel, const QString &snake) {
    QJsonArray arr;
    if (obj.contains(camel) && obj.value(camel).isArray()) {
        arr = obj.value(camel).toArray();
    } else if (obj.contains(snake) && obj.value(snake).isArray()) {
        arr = obj.value(snake).toArray();
    }
    QStringList out;
    out.reserve(arr.size());
    for (const QJsonValue &val : arr) {
        if (val.isString()) {
            out.append(val.toString());
        }
    }
    return out;
}

int parseRingLevel(const QJsonValue &val, int fallback = 1) {
    if (val.isDouble()) {
        return std::clamp(val.toInt(fallback), 1, 3);
    }
    if (val.isString()) {
        const QString s = val.toString();
        if (s.contains(QStringLiteral("Ring3"), Qt::CaseInsensitive) || s == QStringLiteral("3")) {
            return 3;
        }
        if (s.contains(QStringLiteral("Ring2"), Qt::CaseInsensitive) || s == QStringLiteral("2")) {
            return 2;
        }
        if (s.contains(QStringLiteral("Ring1"), Qt::CaseInsensitive) || s == QStringLiteral("1")) {
            return 1;
        }
    }
    return fallback;
}

QString normalizeAiModeState(const QString &raw) {
    const QString lower = raw.trimmed().toLower();
    if (lower == QStringLiteral("disabled_pure_os") || lower == QStringLiteral("disabledpureos")
        || lower == QStringLiteral("off")) {
        return QStringLiteral("DisabledPureOs");
    }
    if (lower == QStringLiteral("sleeping") || lower == QStringLiteral("sleep")) {
        return QStringLiteral("Sleeping");
    }
    return QStringLiteral("Enabled");
}

QString normalizeStepStatus(const QString &raw) {
    const QString lower = raw.trimmed().toLower();
    if (lower == QStringLiteral("completed") || lower == QStringLiteral("done") || lower == QStringLiteral("ok")) {
        return QStringLiteral("done");
    }
    if (lower == QStringLiteral("failed") || lower == QStringLiteral("denied") || lower == QStringLiteral("error")) {
        return QStringLiteral("failed");
    }
    if (lower == QStringLiteral("paused") || lower == QStringLiteral("yielded")) {
        return QStringLiteral("paused");
    }
    return QStringLiteral("running");
}

} // namespace

// ============================================================================
// LiveStepsModel
// ============================================================================

LiveStepsModel::LiveStepsModel(QObject *parent)
    : QAbstractListModel(parent) {}

int LiveStepsModel::rowCount(const QModelIndex &parent) const {
    if (parent.isValid()) {
        return 0;
    }
    return static_cast<int>(steps_.size());
}

QVariant LiveStepsModel::data(const QModelIndex &index, int role) const {
    if (!index.isValid() || index.row() < 0 || index.row() >= steps_.size()) {
        return {};
    }
    const LiveActionStepItem &item = steps_.at(index.row());
    switch (role) {
    case StepIdRole:
        return item.stepId;
    case StepIndexRole:
        return item.stepIndex;
    case ControlTierRole:
        return item.controlTier;
    case ToolNameRole:
        return item.toolName;
    case RingLevelRole:
        return item.ringLevel;
    case SummaryRole:
        return item.summary;
    case StatusRole:
        return item.status;
    case LatencyMsRole:
        return item.latencyMs;
    case IsSnapshotRole:
        return item.isSnapshot;
    default:
        return {};
    }
}

QHash<int, QByteArray> LiveStepsModel::roleNames() const {
    return {
        {StepIdRole, "stepId"},
        {StepIndexRole, "stepIndex"},
        {ControlTierRole, "controlTier"},
        {ToolNameRole, "toolName"},
        {RingLevelRole, "ringLevel"},
        {SummaryRole, "summary"},
        {StatusRole, "status"},
        {LatencyMsRole, "latencyMs"},
        {IsSnapshotRole, "isSnapshot"},
    };
}

void LiveStepsModel::upsertStep(const LiveActionStepItem &step) {
    for (int i = 0; i < steps_.size(); ++i) {
        if (!step.stepId.isEmpty() && steps_.at(i).stepId == step.stepId) {
            steps_[i] = step;
            const QModelIndex idx = index(i);
            emit dataChanged(idx, idx);
            return;
        }
    }

    if (steps_.size() >= kMaxRetainedSteps) {
        beginRemoveRows(QModelIndex(), 0, 0);
        steps_.removeFirst();
        endRemoveRows();
    }

    const int insertPos = static_cast<int>(steps_.size());
    beginInsertRows(QModelIndex(), insertPos, insertPos);
    steps_.append(step);
    endInsertRows();
    emit countChanged();
}

void LiveStepsModel::setSteps(const QVector<LiveActionStepItem> &steps) {
    beginResetModel();
    steps_ = steps;
    if (steps_.size() > kMaxRetainedSteps) {
        steps_.remove(0, steps_.size() - kMaxRetainedSteps);
    }
    endResetModel();
    emit countChanged();
}

void LiveStepsModel::clear() {
    if (steps_.isEmpty()) {
        return;
    }
    beginResetModel();
    steps_.clear();
    endResetModel();
    emit countChanged();
}

// ============================================================================
// SocketChannel (4-byte Big-Endian u32 length-prefixed JSON framing)
// ============================================================================

SocketChannel::SocketChannel(QString channelName, QString socketPath, QObject *parent)
    : QObject(parent),
      channelName_(std::move(channelName)),
      socketPath_(std::move(socketPath)) {
    reconnectTimer_.setSingleShot(true);
    connect(&reconnectTimer_, &QTimer::timeout, this, &SocketChannel::attemptConnect);
    connect(&socket_, &QLocalSocket::connected, this, &SocketChannel::handleConnected);
    connect(&socket_, &QLocalSocket::disconnected, this, &SocketChannel::handleDisconnected);
    connect(&socket_, &QLocalSocket::readyRead, this, &SocketChannel::handleReadyRead);
    connect(&socket_, &QLocalSocket::errorOccurred, this, &SocketChannel::handleError);
}

bool SocketChannel::isConnected() const noexcept {
    return connected_ && socket_.state() == QLocalSocket::ConnectedState;
}

void SocketChannel::start() {
    if (reconnectEnabled_) {
        attemptConnect();
    }
}

void SocketChannel::setReconnectEnabled(bool enabled) {
    reconnectEnabled_ = enabled;
    if (!enabled) {
        reconnectTimer_.stop();
        if (socket_.state() != QLocalSocket::UnconnectedState) {
            socket_.abort();
        }
    } else if (!isConnected()) {
        backoffMs_ = kInitialBackoffMs;
        attemptConnect();
    }
}

void SocketChannel::reconnectNow() {
    reconnectTimer_.stop();
    backoffMs_ = kInitialBackoffMs;
    if (socket_.state() != QLocalSocket::UnconnectedState) {
        socket_.abort();
    }
    attemptConnect();
}

bool SocketChannel::sendJson(const QJsonObject &payload) {
    if (!isConnected()) {
        return false;
    }

    const QByteArray body = QJsonDocument(payload).toJson(QJsonDocument::Compact);
    if (body.isEmpty() || static_cast<quint64>(body.size()) > kMaxFrameBytes) {
        qCWarning(lcHudIpc) << channelName_ << "rejected outbound frame size:" << body.size();
        return false;
    }

    QByteArray frame;
    frame.resize(4 + body.size());
    qToBigEndian<quint32>(static_cast<quint32>(body.size()), reinterpret_cast<uchar *>(frame.data()));
    std::copy(body.cbegin(), body.cend(), frame.begin() + 4);

    const qint64 written = socket_.write(frame);
    if (written != frame.size()) {
        qCWarning(lcHudIpc) << channelName_ << "short write on IPC socket";
        return false;
    }
    socket_.flush();
    return true;
}

void SocketChannel::attemptConnect() {
    if (!reconnectEnabled_ || socket_.state() == QLocalSocket::ConnectedState
        || socket_.state() == QLocalSocket::ConnectingState) {
        return;
    }
    readBuffer_.clear();
    socket_.connectToServer(socketPath_, QIODevice::ReadWrite);
}

void SocketChannel::handleConnected() {
    backoffMs_ = kInitialBackoffMs;
    readBuffer_.clear();
    if (!connected_) {
        connected_ = true;
        emit connectedChanged(true);
    }

    if (channelName_ == QStringLiteral("priv")) {
        // PrivilegedRequest::SubscribeHumanYield (crates/lirai-proto/src/security.rs)
        sendJson(QJsonObject{{QStringLiteral("op"), QStringLiteral("subscribe_human_yield")}});
    } else {
        sendJson(QJsonObject{
            {QStringLiteral("event"), QStringLiteral("hud_subscribe")},
            {QStringLiteral("data"), QJsonObject{
                {QStringLiteral("client"), QStringLiteral("lirai-hud")},
                {QStringLiteral("version"), QStringLiteral(LIRAI_HUD_VERSION)},
            }},
        });
    }
}

void SocketChannel::handleDisconnected() {
    readBuffer_.clear();
    if (connected_) {
        connected_ = false;
        emit connectedChanged(false);
    }
    scheduleReconnect();
}

void SocketChannel::handleError(QLocalSocket::LocalSocketError /*socketError*/) {
    if (connected_) {
        connected_ = false;
        emit connectedChanged(false);
    }
    scheduleReconnect();
}

void SocketChannel::scheduleReconnect() {
    if (!reconnectEnabled_) {
        return;
    }
    if (!reconnectTimer_.isActive()) {
        reconnectTimer_.start(backoffMs_);
        backoffMs_ = std::min(backoffMs_ * 2, kMaxBackoffMs);
    }
}

void SocketChannel::handleReadyRead() {
    readBuffer_.append(socket_.readAll());

    while (readBuffer_.size() >= 4) {
        const quint32 frameLen = qFromBigEndian<quint32>(
            reinterpret_cast<const uchar *>(readBuffer_.constData()));
        if (frameLen == 0 || frameLen > kMaxFrameBytes) {
            qCWarning(lcHudIpc) << channelName_ << "invalid frame length:" << frameLen << "— resetting stream";
            readBuffer_.clear();
            socket_.abort();
            return;
        }

        const qsizetype totalRequired = 4 + static_cast<qsizetype>(frameLen);
        if (readBuffer_.size() < totalRequired) {
            return;
        }

        const QByteArray payloadBytes = readBuffer_.mid(4, static_cast<qsizetype>(frameLen));
        readBuffer_.remove(0, totalRequired);

        QJsonParseError parseError{};
        const QJsonDocument doc = QJsonDocument::fromJson(payloadBytes, &parseError);
        if (parseError.error != QJsonParseError::NoError || !doc.isObject()) {
            qCWarning(lcHudIpc) << channelName_ << "invalid JSON frame:" << parseError.errorString();
            continue;
        }
        emit frameReceived(doc.object());
    }
}

// ============================================================================
// IpcClient
// ============================================================================

IpcClient::IpcClient(ThemeModel *themeModel, QObject *parent)
    : QObject(parent),
      themeModel_(themeModel),
      clarificationBox_{
          {QStringLiteral("visible"), false},
          {QStringLiteral("x"), 0},
          {QStringLiteral("y"), 0},
          {QStringLiteral("width"), 0},
          {QStringLiteral("height"), 0},
          {QStringLiteral("confidence"), 1.0},
          {QStringLiteral("question"), QString()},
          {QStringLiteral("targetLabel"), QString()},
      },
      pendingPermission_{
          {QStringLiteral("active"), false},
          {QStringLiteral("requestId"), QString()},
          {QStringLiteral("sessionId"), QString()},
          {QStringLiteral("ringLevel"), 3},
          {QStringLiteral("actionTitle"), QString()},
          {QStringLiteral("toolName"), QString()},
          {QStringLiteral("commandSummary"), QString()},
          {QStringLiteral("affectedPaths"), QStringList{}},
          {QStringLiteral("isTainted"), false},
          {QStringLiteral("taintSources"), QStringList{}},
          {QStringLiteral("challengeToken"), QString()},
          {QStringLiteral("ttlSeconds"), 30},
          {QStringLiteral("remainingSeconds"), 0},
      },
      sentinelAlert_{
          {QStringLiteral("active"), false},
          {QStringLiteral("alertId"), QString()},
          {QStringLiteral("severity"), QStringLiteral("high")},
          {QStringLiteral("source"), QString()},
          {QStringLiteral("description"), QString()},
          {QStringLiteral("actionTaken"), QString()},
          {QStringLiteral("timestamp"), QString()},
      } {
    brainChannel_ = new SocketChannel(QStringLiteral("brain"), resolveRuntimeSocketPath(QStringLiteral("brain.sock")), this);
    coreChannel_ = new SocketChannel(QStringLiteral("core"), resolveRuntimeSocketPath(QStringLiteral("core.sock")), this);
    voiceChannel_ = new SocketChannel(QStringLiteral("voice"), resolveRuntimeSocketPath(QStringLiteral("voice.sock")), this);
    privChannel_ = new SocketChannel(QStringLiteral("priv"), resolvePrivilegedSocketPath(), this);

    connect(brainChannel_, &SocketChannel::connectedChanged, this, &IpcClient::onBrainConnectedChanged);
    connect(brainChannel_, &SocketChannel::frameReceived, this, &IpcClient::onBrainFrame);
    connect(coreChannel_, &SocketChannel::frameReceived, this, &IpcClient::onCoreFrame);
    connect(voiceChannel_, &SocketChannel::frameReceived, this, &IpcClient::onVoiceFrame);
    connect(privChannel_, &SocketChannel::frameReceived, this, &IpcClient::onPrivFrame);

    ramPollTimer_.setInterval(2000);
    connect(&ramPollTimer_, &QTimer::timeout, this, &IpcClient::refreshLocalRamUsage);

    permissionTtlTimer_.setInterval(1000);
    connect(&permissionTtlTimer_, &QTimer::timeout, this, &IpcClient::tickPermissionCountdown);

    isLiveIso_ = QFileInfo::exists(QStringLiteral("/run/archiso"))
        || qEnvironmentVariable("LIRAI_LIVE_ISO") == QStringLiteral("1");

    loadStartupAiModeFromEnv();
}

QString IpcClient::resolvePureOsMarkerPath() {
    const QString configHome = qEnvironmentVariable("XDG_CONFIG_HOME");
    const QString liraiConfigDir = configHome.isEmpty()
        ? QDir::home().filePath(QStringLiteral(".config/lirai"))
        : QDir(configHome).filePath(QStringLiteral("lirai"));
    return QDir(liraiConfigDir).filePath(QStringLiteral("pure-os-mode"));
}

void IpcClient::syncPureOsMarkerFile(bool aiEnabled) {
#ifdef Q_OS_LINUX
    const QString markerPath = resolvePureOsMarkerPath();
    if (aiEnabled) {
        QFile::remove(markerPath);
    } else {
        const QFileInfo fi(markerPath);
        QDir().mkpath(fi.absolutePath());
        QFile marker(markerPath);
        if (marker.open(QIODevice::WriteOnly | QIODevice::Truncate)) {
            marker.write("1\n");
            marker.close();
        }
    }
#else
    (void)aiEnabled;
#endif
}

void IpcClient::loadStartupAiModeFromEnv() {
    const QString envEnabled = qEnvironmentVariable("LIRAI_AI_ENABLED").trimmed().toLower();
    bool pureOs = (envEnabled == QStringLiteral("false") || envEnabled == QStringLiteral("0")
                   || envEnabled == QStringLiteral("off") || envEnabled == QStringLiteral("disabled"));
#ifdef Q_OS_LINUX
    if (envEnabled.isEmpty() && QFile::exists(resolvePureOsMarkerPath())) {
        pureOs = true;
    }
#endif
    if (pureOs) {
        aiEnabled_ = false;
        aiModeState_ = QStringLiteral("DisabledPureOs");
        voiceState_ = QStringLiteral("disabled");
        tier3State_ = QStringLiteral("Nonaktif");
        brainChannel_->setReconnectEnabled(false);
        voiceChannel_->setReconnectEnabled(false);
    }
}

void IpcClient::start() {
    refreshLocalRamUsage();
    ramPollTimer_.start();

    coreChannel_->start();
    privChannel_->start();
    if (aiEnabled_) {
        brainChannel_->start();
        voiceChannel_->start();
    }
}

QString IpcClient::resolveRuntimeSocketPath(const QString &socketFileName) {
    QString runtimeDir = qEnvironmentVariable("XDG_RUNTIME_DIR");
    if (runtimeDir.isEmpty()) {
#ifdef Q_OS_UNIX
        runtimeDir = QStringLiteral("/run/user/%1").arg(static_cast<qulonglong>(::getuid()));
#else
        runtimeDir = QDir(QDir::tempPath()).filePath(QStringLiteral("lirai-runtime"));
#endif
    }
    return QDir(runtimeDir).filePath(QStringLiteral("lirai/%1").arg(socketFileName));
}

QString IpcClient::resolvePrivilegedSocketPath() {
    const QString overridePath = qEnvironmentVariable("LIRAI_PRIV_SOCK");
    if (!overridePath.isEmpty()) {
        return overridePath;
    }
    return QStringLiteral("/run/lirai-sys/priv.sock");
}

bool IpcClient::hasActiveModal() const noexcept {
    return pendingPermission_.value(QStringLiteral("active")).toBool()
        || sentinelAlert_.value(QStringLiteral("active")).toBool();
}

bool IpcClient::cursorOverlayVisible() const noexcept {
    return cursorAuraActive_ || clarificationBox_.value(QStringLiteral("visible")).toBool();
}

void IpcClient::setTextInputActive(bool active) {
    if (textInputActive_ == active) {
        return;
    }
    textInputActive_ = active;
    emit textInputActiveChanged();
    if (active) {
        emit focusTextIntentRequested();
    }
}

void IpcClient::recordPhysicalPointerPress(const QPointF &pos) {
    lastPressPos_ = pos;
    pressTimer_.restart();
    hasPhysicalPress_ = true;
    hasVerifiedPhysicalRelease_ = false;
}

void IpcClient::recordPhysicalPointerRelease(const QPointF &pos) {
    if (!hasPhysicalPress_) {
        return;
    }
    const qint64 heldMs = pressTimer_.elapsed();
    const double dx = pos.x() - lastPressPos_.x();
    const double dy = pos.y() - lastPressPos_.y();
    const double travelPx = std::hypot(dx, dy);

    // Reject impossible instantaneous 0ms synthetic injections or runaway drags.
    if (heldMs >= 15 && heldMs <= 15000 && travelPx <= 64.0) {
        releaseTimer_.restart();
        hasVerifiedPhysicalRelease_ = true;
    } else {
        hasVerifiedPhysicalRelease_ = false;
    }
    hasPhysicalPress_ = false;
}

bool IpcClient::consumeVerifiedPhysicalClick() {
    const bool valid = hasVerifiedPhysicalRelease_ && releaseTimer_.isValid() && releaseTimer_.elapsed() <= 350;
    hasVerifiedPhysicalRelease_ = false;
    hasPhysicalPress_ = false;
    return valid;
}

// ============================================================================
// QML Invokables
// ============================================================================

void IpcClient::toggleAiMode() {
    const bool nextEnabled = !aiEnabled_;
    const QString protoState = nextEnabled ? QStringLiteral("enabled") : QStringLiteral("disabled_pure_os");
    const QString hudState = nextEnabled ? QStringLiteral("Enabled") : QStringLiteral("DisabledPureOs");

    const QJsonObject payload{
        {QStringLiteral("event"), QStringLiteral("ai_mode_changed")},
        {QStringLiteral("data"), QJsonObject{
            {QStringLiteral("state"), protoState},
            {QStringLiteral("active_model"), nextEnabled ? QJsonValue(activeModelName_) : QJsonValue::Null},
        }},
    };

    if (nextEnabled) {
        // Remove ~/.config/lirai/pure-os-mode BEFORE starting systemd user units so
        // ConditionPathExists=!%E/lirai/pure-os-mode allows lirai-brain & lirai-voice to start.
        syncPureOsMarkerFile(true);
        QProcess::startDetached(
            QStringLiteral("systemctl"),
            {QStringLiteral("--user"), QStringLiteral("set-environment"), QStringLiteral("LIRAI_AI_ENABLED=true")});
        applyAiModeState(hudState, true);
        brainChannel_->setReconnectEnabled(true);
        voiceChannel_->setReconnectEnabled(true);
        if (!brainChannel_->sendJson(payload)) {
            QProcess::startDetached(
                QStringLiteral("systemctl"),
                {QStringLiteral("--user"), QStringLiteral("start"),
                 QStringLiteral("lirai-brain.service"), QStringLiteral("lirai-voice.service")});
        }
        brainChannel_->reconnectNow();
        voiceChannel_->reconnectNow();
        coreChannel_->sendJson(payload);
    } else {
        brainChannel_->sendJson(payload);
        coreChannel_->sendJson(payload);
        syncPureOsMarkerFile(false);
        QProcess::startDetached(
            QStringLiteral("systemctl"),
            {QStringLiteral("--user"), QStringLiteral("set-environment"), QStringLiteral("LIRAI_AI_ENABLED=false")});
        QProcess::startDetached(
            QStringLiteral("systemctl"),
            {QStringLiteral("--user"), QStringLiteral("stop"),
             QStringLiteral("lirai-brain.service"), QStringLiteral("lirai-voice.service")});
        applyAiModeState(hudState, false);
        brainChannel_->setReconnectEnabled(false);
        voiceChannel_->setReconnectEnabled(false);
    }
}

void IpcClient::openStudioUi(const QString &tabName) {
    const QString safeTab = tabName.trimmed().isEmpty() ? QStringLiteral("models") : tabName.trimmed();
    const QJsonObject msg{
        {QStringLiteral("event"), QStringLiteral("open_studio_ui")},
        {QStringLiteral("data"), QJsonObject{{QStringLiteral("tab"), safeTab}}},
    };
    coreChannel_->sendJson(msg);

    // On-demand Tauri v2 Studio UI (0 MB RAM when closed).
    QProcess::startDetached(QStringLiteral("lirai-studio-ui"), {QStringLiteral("--tab"), safeTab});
}

void IpcClient::triggerLastUndo() {
    const QString targetSession = !currentSessionId_.isEmpty() ? currentSessionId_ : lastUndoableSessionId_;
    if (targetSession.isEmpty()) {
        openStudioUi(QStringLiteral("undo"));
        return;
    }

    // PrivilegedRequest::UndoSession (crates/lirai-proto/src/security.rs)
    privChannel_->sendJson(QJsonObject{
        {QStringLiteral("op"), QStringLiteral("undo_session")},
        {QStringLiteral("payload"), QJsonObject{{QStringLiteral("session_id"), targetSession}}},
    });

    // HudEvent::SessionControl (crates/lirai-proto/src/hud.rs)
    brainChannel_->sendJson(QJsonObject{
        {QStringLiteral("event"), QStringLiteral("session_control")},
        {QStringLiteral("data"), QJsonObject{
            {QStringLiteral("session_id"), targetSession},
            {QStringLiteral("action"), QStringLiteral("undo")},
        }},
    });
}

void IpcClient::pauseSession() {
    sessionPaused_ = !sessionPaused_;
    emit sessionPausedChanged();

    const QJsonObject payload{
        {QStringLiteral("event"), QStringLiteral("session_control")},
        {QStringLiteral("data"), QJsonObject{
            {QStringLiteral("session_id"), currentSessionId_},
            {QStringLiteral("action"), sessionPaused_ ? QStringLiteral("pause") : QStringLiteral("resume")},
        }},
    };
    brainChannel_->sendJson(payload);
    coreChannel_->sendJson(payload);
}

void IpcClient::humanTakeOver() {
    const bool wasOverlay = cursorOverlayVisible();
    if (cursorAuraActive_) {
        cursorAuraActive_ = false;
        emit cursorAuraActiveChanged();
    }
    if (!sessionPaused_) {
        sessionPaused_ = true;
        emit sessionPausedChanged();
    }
    if (tier3State_ != QStringLiteral("Yield")) {
        tier3State_ = QStringLiteral("Yield");
        emit tier3StateChanged();
    }
    if (wasOverlay != cursorOverlayVisible()) {
        emit cursorOverlayVisibleChanged();
    }

    // HudEvent::HumanYield (crates/lirai-proto/src/hud.rs + voice.rs)
    const QJsonObject yieldEvent{
        {QStringLiteral("event"), QStringLiteral("human_yield")},
        {QStringLiteral("data"), QJsonObject{
            {QStringLiteral("yielded"), true},
            {QStringLiteral("trigger"), QStringLiteral("hud_takeover_button")},
            {QStringLiteral("timestamp_ms"), QDateTime::currentMSecsSinceEpoch()},
        }},
    };
    coreChannel_->sendJson(yieldEvent);
    brainChannel_->sendJson(yieldEvent);

    if (!currentSessionId_.isEmpty()) {
        brainChannel_->sendJson(QJsonObject{
            {QStringLiteral("event"), QStringLiteral("session_control")},
            {QStringLiteral("data"), QJsonObject{
                {QStringLiteral("session_id"), currentSessionId_},
                {QStringLiteral("action"), QStringLiteral("human_takeover")},
            }},
        });
    }
}

void IpcClient::approveRing3WithPhysicalClick(const QString &requestId) {
    const bool active = pendingPermission_.value(QStringLiteral("active")).toBool();
    const QString currentId = pendingPermission_.value(QStringLiteral("requestId")).toString();
    const int remaining = pendingPermission_.value(QStringLiteral("remainingSeconds")).toInt();

    if (!active || requestId.isEmpty() || requestId != currentId) {
        return;
    }
    if (remaining <= 0) {
        emit ring3Feedback(QStringLiteral("Waktu konfirmasi 30 detik habis (TTL kedaluwarsa)."), true);
        denyRing3(requestId);
        return;
    }

    // Anti-automated click guard: require real C++-observed physical pointer press+release.
    if (!consumeVerifiedPhysicalClick()) {
        qCWarning(lcHudIpc) << "Blocked non-physical Ring 3 approval attempt for request:" << requestId;
        emit ring3Feedback(QStringLiteral("Klik fisik mouse manusia diperlukan untuk menerbitkan physical_nonce."), true);
        return;
    }

    // Root-signed PhysicalNonce MUST be minted by lirai-privileged (/run/lirai-sys/priv.sock).
    if (!privChannel_->isConnected()) {
        qCWarning(lcHudIpc) << "Cannot issue Ring 3 PhysicalNonce: priv.sock is disconnected";
        emit ring3Feedback(
            QStringLiteral("Koneksi ke lirai-privileged (/run/lirai-sys/priv.sock) terputus — physical_nonce tidak dapat diterbitkan."),
            true);
        return;
    }

    const QString sessionId = pendingPermission_.value(QStringLiteral("sessionId")).toString();
    awaitingNonceRequestId_ = requestId;
    awaitingNonceSessionId_ = sessionId;

    // Request lirai-privileged to mint & sign the authoritative HMAC-SHA256 PhysicalNonce (30s TTL).
    // onPrivFrame() handles result == "nonce_issued" and forwards it in HudEvent::Ring3PromptResolved.
    const bool sent = privChannel_->sendJson(QJsonObject{
        {QStringLiteral("op"), QStringLiteral("issue_physical_nonce")},
        {QStringLiteral("payload"), QJsonObject{
            {QStringLiteral("request_id"), requestId},
            {QStringLiteral("session_id"), sessionId},
        }},
    });
    if (!sent) {
        awaitingNonceRequestId_.clear();
        awaitingNonceSessionId_.clear();
        emit ring3Feedback(QStringLiteral("Gagal mengirim permintaan physical_nonce ke lirai-privileged."), true);
        return;
    }

    emit ring3Feedback(QStringLiteral("Meminta tanda tangan physical_nonce dari lirai-privileged..."), false);
}

void IpcClient::denyRing3(const QString &requestId) {
    const QString currentId = pendingPermission_.value(QStringLiteral("requestId")).toString();
    const QString effectiveId = !requestId.isEmpty() ? requestId : currentId;
    pendingSecLabNetAudit_ = false;
    awaitingNonceRequestId_.clear();
    awaitingNonceSessionId_.clear();

    if (effectiveId.isEmpty()) {
        clearPendingPermission();
        return;
    }

    const QJsonObject resolvedEvent{
        {QStringLiteral("event"), QStringLiteral("ring3_prompt_resolved")},
        {QStringLiteral("data"), QJsonObject{
            {QStringLiteral("request_id"), effectiveId},
            {QStringLiteral("approved"), false},
            {QStringLiteral("physical_nonce"), QJsonValue::Null},
        }},
    };
    brainChannel_->sendJson(resolvedEvent);

    clearPendingPermission();
}

void IpcClient::switchSecurityProfile(const QString &profile) {
    static const QStringList kValidProfiles{
        QStringLiteral("daily"),
        QStringLiteral("seclab_standard"),
        QStringLiteral("seclab_netaudit"),
    };
    if (!kValidProfiles.contains(profile)) {
        return;
    }

    const bool isNetAudit = (profile == QStringLiteral("seclab_netaudit"));
    pendingSecLabNetAudit_ = isNetAudit;

    // PrivilegedRequest::SecLabSwitchMode (crates/lirai-proto/src/security.rs)
    // brainChannel_ is notified of security_profile_changed only after lirai-privileged
    // confirms via result == "sec_lab_state" (never prematurely before Ring 3 approval).
    const bool sent = privChannel_->sendJson(QJsonObject{
        {QStringLiteral("op"), QStringLiteral("sec_lab_switch_mode")},
        {QStringLiteral("payload"), QJsonObject{
            {QStringLiteral("mode"), profile},
            {QStringLiteral("scope"), QJsonValue::Null},
            {QStringLiteral("physical_nonce"), QJsonValue::Null},
        }},
    });
    if (!sent) {
        pendingSecLabNetAudit_ = false;
    }
}

void IpcClient::submitTextIntent(const QString &text) {
    const QString cleaned = text.trimmed();
    if (cleaned.isEmpty()) {
        return;
    }

    if (!aiEnabled_) {
        openStudioUi(QStringLiteral("models"));
        setTextInputActive(false);
        return;
    }

    voiceTranscript_ = cleaned;
    emit voiceTranscriptChanged();

    const QJsonObject intent{
        {QStringLiteral("event"), QStringLiteral("text_intent")},
        {QStringLiteral("data"), QJsonObject{
            {QStringLiteral("input_mode"), QStringLiteral("text")},
            {QStringLiteral("text"), cleaned},
            {QStringLiteral("timestamp_ms"), QDateTime::currentMSecsSinceEpoch()},
        }},
    };
    brainChannel_->sendJson(intent);
    setTextInputActive(false);
}

void IpcClient::launchDockApp(const QString &appId) {
    if (appId == QStringLiteral("installer")) {
        launchInstaller();
        return;
    }
    if (appId == QStringLiteral("apphub")) {
        openStudioUi(QStringLiteral("apphub"));
        return;
    }
    if (appId == QStringLiteral("seclab")) {
        openStudioUi(QStringLiteral("seclab"));
        return;
    }
    if (appId == QStringLiteral("studio")) {
        openStudioUi(QStringLiteral("cognition"));
        return;
    }

    // Exact ToolCall::WmAction serde tag/args format (Section 4.2 & crates/lirai-proto/src/tool.rs)
    const QJsonObject req{
        {QStringLiteral("session_id"), QStringLiteral("hud-dock")},
        {QStringLiteral("step_index"), 0},
        {QStringLiteral("control_tier"), 1},
        {QStringLiteral("taint"), QJsonObject{
            {QStringLiteral("is_tainted"), false},
            {QStringLiteral("sources"), QJsonArray{}},
        }},
        {QStringLiteral("physical_nonce"), QJsonValue::Null},
        {QStringLiteral("call"), QJsonObject{
            {QStringLiteral("tool"), QStringLiteral("WmAction")},
            {QStringLiteral("args"), QJsonObject{
                {QStringLiteral("action"), QStringLiteral("launch_or_focus")},
                {QStringLiteral("target_window"), appId},
                {QStringLiteral("layout"), QJsonValue::Null},
            }},
        }},
    };
    if (!coreChannel_->sendJson(req)) {
        if (appId == QStringLiteral("files")) {
            QProcess::startDetached(QStringLiteral("xdg-open"), {QDir::homePath()});
        } else if (appId == QStringLiteral("browser")) {
            QProcess::startDetached(QStringLiteral("xdg-open"), {QStringLiteral("https://")});
        }
    }
}

void IpcClient::launchInstaller() {
    auto handled = std::make_shared<bool>(false);
    auto *sudoProbe = new QProcess(this);

    connect(sudoProbe, &QProcess::finished, this, [sudoProbe, handled](int exitCode, QProcess::ExitStatus exitStatus) {
        if (*handled) {
            return;
        }
        *handled = true;
        sudoProbe->deleteLater();

        if (exitStatus == QProcess::NormalExit && exitCode == 0) {
            QProcess::startDetached(
                QStringLiteral("sudo"),
                {QStringLiteral("-n"), QStringLiteral("-E"), QStringLiteral("calamares")});
        } else {
            QProcess::startDetached(QStringLiteral("pkexec"), {QStringLiteral("calamares")});
        }
    });

    connect(sudoProbe, &QProcess::errorOccurred, this, [sudoProbe, handled](QProcess::ProcessError /*err*/) {
        if (*handled) {
            return;
        }
        *handled = true;
        sudoProbe->deleteLater();
        QProcess::startDetached(QStringLiteral("pkexec"), {QStringLiteral("calamares")});
    });

    sudoProbe->start(QStringLiteral("sudo"), {QStringLiteral("-n"), QStringLiteral("true")});
}

void IpcClient::dismissSentinelAlert(const QString &alertId) {
    const bool wasModal = hasActiveModal();
    const QString currentAlertId = sentinelAlert_.value(QStringLiteral("alertId")).toString();
    const QString dismissedId = !alertId.isEmpty() ? alertId : currentAlertId;
    if (!dismissedId.isEmpty()) {
        lastDismissedAlertId_ = dismissedId;
    }
    sentinelAlert_[QStringLiteral("active")] = false;
    emit sentinelAlertChanged();
    if (wasModal != hasActiveModal()) {
        emit hasActiveModalChanged();
    }
}

void IpcClient::toggleTextIntentBar() {
    setTextInputActive(!textInputActive_);
}

void IpcClient::dismissClarification() {
    if (!clarificationBox_.value(QStringLiteral("visible")).toBool()) {
        return;
    }
    clarificationBox_[QStringLiteral("visible")] = false;
    emit clarificationBoxChanged();
    emit cursorOverlayVisibleChanged();
}

// ============================================================================
// Inbound IPC Event Handlers (Full lirai-proto HudEvent / VoiceEvent / Priv)
// ============================================================================

void IpcClient::onBrainConnectedChanged(bool connected) {
    if (brainConnected_ != connected) {
        brainConnected_ = connected;
        emit brainConnectedChanged();
    }
}

void IpcClient::onBrainFrame(const QJsonObject &frame) {
    dispatchCommonHudEvent(frame);
}

void IpcClient::onCoreFrame(const QJsonObject &frame) {
    dispatchCommonHudEvent(frame);
}

void IpcClient::onVoiceFrame(const QJsonObject &frame) {
    // Support both raw VoiceEvent frames on voice.sock and wrapped HudEvent::VoiceUpdate frames
    const QString ev = jsonString(frame, QStringLiteral("event"), QStringLiteral("type"));
    if (ev == QStringLiteral("voice_update")) {
        dispatchCommonHudEvent(frame);
        return;
    }

    const QJsonObject data = frame.contains(QStringLiteral("data")) && frame.value(QStringLiteral("data")).isObject()
        ? frame.value(QStringLiteral("data")).toObject()
        : frame;

    if (ev == QStringLiteral("wake") || ev == QStringLiteral("voice:wake") || ev == QStringLiteral("Wake")) {
        voiceState_ = QStringLiteral("listening");
        emit voiceStateChanged();
    } else if (ev == QStringLiteral("interrupt") || ev == QStringLiteral("voice:interrupt") || ev == QStringLiteral("Interrupt")) {
        voiceState_ = QStringLiteral("barge_in");
        emit voiceStateChanged();
    } else if (ev == QStringLiteral("stt_partial") || ev == QStringLiteral("SttPartial")
               || ev == QStringLiteral("stt_final") || ev == QStringLiteral("SttFinal")) {
        const QString text = jsonString(data, QStringLiteral("text"), QStringLiteral("transcript"));
        if (text != voiceTranscript_) {
            voiceTranscript_ = text;
            emit voiceTranscriptChanged();
        }
        if (data.contains(QStringLiteral("audio_level")) || data.contains(QStringLiteral("audioLevel"))) {
            const double lvl = std::clamp(
                jsonDouble(data, QStringLiteral("audioLevel"), QStringLiteral("audio_level"), 0.2), 0.08, 1.0);
            if (audioLevels_.size() >= 6) {
                audioLevels_.removeFirst();
            }
            audioLevels_.append(lvl);
            emit audioLevelsChanged();
        }
        voiceState_ = ev.contains(QStringLiteral("final"), Qt::CaseInsensitive)
            ? QStringLiteral("thinking")
            : QStringLiteral("listening");
        emit voiceStateChanged();
    } else if (ev == QStringLiteral("speak_chunk") || ev == QStringLiteral("SpeakChunk")
               || ev == QStringLiteral("audio_filler") || ev == QStringLiteral("AudioFiller")) {
        const bool isFinal = jsonBool(data, QStringLiteral("isFinal"), QStringLiteral("is_final"), false);
        voiceState_ = isFinal ? QStringLiteral("idle") : QStringLiteral("speaking");
        emit voiceStateChanged();
    } else if (ev == QStringLiteral("mic_hotplug") || ev == QStringLiteral("MicHotplug")) {
        const bool connected = jsonBool(data, QStringLiteral("connected"), QStringLiteral("available"), true);
        const bool fallbackText = jsonBool(data, QStringLiteral("fallbackToText"), QStringLiteral("fallback_to_text"), !connected);
        voiceState_ = connected ? QStringLiteral("idle") : QStringLiteral("mic_offline");
        emit voiceStateChanged();
        if (!connected || fallbackText) {
            setTextInputActive(true);
        }
    } else if (ev == QStringLiteral("voice_idle")) {
        voiceState_ = QStringLiteral("idle");
        emit voiceStateChanged();
    }

    if (data.contains(QStringLiteral("levels")) && data.value(QStringLiteral("levels")).isArray()) {
        const QJsonArray arr = data.value(QStringLiteral("levels")).toArray();
        QVariantList levels;
        levels.reserve(arr.size());
        for (const QJsonValue &val : arr) {
            levels.append(std::clamp(val.toDouble(0.1), 0.05, 1.0));
        }
        if (!levels.isEmpty()) {
            audioLevels_ = levels;
            emit audioLevelsChanged();
        }
    }
}

void IpcClient::onPrivFrame(const QJsonObject &frame) {
    // Handle PrivilegedResponse tagged {"result": "...", "payload": ...}
    if (frame.contains(QStringLiteral("result")) && frame.value(QStringLiteral("result")).isString()) {
        const QString resultTag = frame.value(QStringLiteral("result")).toString();
        const QJsonValue payloadVal = frame.value(QStringLiteral("payload"));
        const QJsonObject payloadObj = payloadVal.isObject() ? payloadVal.toObject() : QJsonObject{};

        if (resultTag == QStringLiteral("nonce_issued") && payloadVal.isObject()) {
            const QString issuedReqId = jsonString(payloadObj, QStringLiteral("requestId"), QStringLiteral("request_id"));
            if (awaitingNonceRequestId_.isEmpty() || issuedReqId != awaitingNonceRequestId_) {
                qCWarning(lcHudIpc) << "Ignoring unexpected nonce_issued for request:" << issuedReqId;
                return;
            }

            // Forward the exact root-signed PhysicalNonce from lirai-privileged to lirai-brain
            brainChannel_->sendJson(QJsonObject{
                {QStringLiteral("event"), QStringLiteral("ring3_prompt_resolved")},
                {QStringLiteral("data"), QJsonObject{
                    {QStringLiteral("request_id"), issuedReqId},
                    {QStringLiteral("approved"), true},
                    {QStringLiteral("physical_nonce"), payloadObj},
                }},
            });

            // Complete pending SecLab NetAudit activation with the root-signed PhysicalNonce
            if (pendingSecLabNetAudit_) {
                pendingSecLabNetAudit_ = false;
                privChannel_->sendJson(QJsonObject{
                    {QStringLiteral("op"), QStringLiteral("sec_lab_switch_mode")},
                    {QStringLiteral("payload"), QJsonObject{
                        {QStringLiteral("mode"), QStringLiteral("seclab_netaudit")},
                        {QStringLiteral("scope"), QJsonValue::Null},
                        {QStringLiteral("physical_nonce"), payloadObj},
                    }},
                });
            }

            awaitingNonceRequestId_.clear();
            awaitingNonceSessionId_.clear();
            clearPendingPermission();
            return;
        }
        if (resultTag == QStringLiteral("denied")) {
            const QString status = jsonString(payloadObj, QStringLiteral("status"), QStringLiteral("status"));
            const QString reason = jsonString(payloadObj, QStringLiteral("reason"), QStringLiteral("reason"));
            if (status == QStringLiteral("denied_ring3_nonce_required")) {
                const QString reqId = pendingSecLabNetAudit_
                    ? QStringLiteral("seclab-netaudit-%1").arg(QDateTime::currentMSecsSinceEpoch())
                    : QStringLiteral("ring3-%1").arg(QDateTime::currentMSecsSinceEpoch());
                QJsonObject promptObj{
                    {QStringLiteral("request_id"), reqId},
                    {QStringLiteral("session_id"), currentSessionId_.isEmpty() ? QStringLiteral("hud-seclab") : currentSessionId_},
                    {QStringLiteral("title"), pendingSecLabNetAudit_
                        ? QStringLiteral("Aktifkan SecLab NetAudit (Rootful + --network=host)")
                        : QStringLiteral("Konfirmasi Aksi Kritis Ring 3")},
                    {QStringLiteral("description"), reason.isEmpty()
                        ? QStringLiteral("Aksi Ring 3 memerlukan tanda tangan physical_nonce dari klik fisik manusia.")
                        : reason},
                    {QStringLiteral("tool_name"), pendingSecLabNetAudit_
                        ? QStringLiteral("SecLabControl")
                        : QStringLiteral("SysExecPrivileged")},
                    {QStringLiteral("affected_paths"), pendingSecLabNetAudit_
                        ? QJsonArray{QStringLiteral("/etc/lirai/seclab_scope.json"), QStringLiteral("/var/lib/lirai-seclab")}
                        : QJsonArray{}},
                    {QStringLiteral("ttl_seconds"), 30},
                };
                applyRing3Prompt(promptObj);
            } else {
                awaitingNonceRequestId_.clear();
                awaitingNonceSessionId_.clear();
                emit ring3Feedback(
                    reason.isEmpty() ? QStringLiteral("Aksi ditolak oleh lirai-privileged.") : reason,
                    true);
            }
            return;
        }
        if (resultTag == QStringLiteral("error")) {
            if (!awaitingNonceRequestId_.isEmpty()) {
                awaitingNonceRequestId_.clear();
                awaitingNonceSessionId_.clear();
                const QString msg = jsonString(payloadObj, QStringLiteral("message"), QStringLiteral("message"),
                                               QStringLiteral("Gagal menerbitkan physical_nonce dari lirai-privileged."));
                emit ring3Feedback(msg, true);
            }
            return;
        }
        if (resultTag == QStringLiteral("human_yield")) {
            dispatchCommonHudEvent(QJsonObject{
                {QStringLiteral("event"), QStringLiteral("human_yield")},
                {QStringLiteral("data"), payloadObj},
            });
            return;
        }
        if (resultTag == QStringLiteral("sec_lab_state")) {
            const QString mode = jsonString(payloadObj, QStringLiteral("mode"), QStringLiteral("mode"), securityProfile_);
            applySecurityProfile(mode);
            brainChannel_->sendJson(QJsonObject{
                {QStringLiteral("event"), QStringLiteral("security_profile_changed")},
                {QStringLiteral("data"), QJsonObject{{QStringLiteral("mode"), mode}}},
            });
            return;
        }
        if (resultTag == QStringLiteral("snapshot_created")) {
            const QString sid = jsonString(payloadObj, QStringLiteral("sessionId"), QStringLiteral("session_id"), currentSessionId_);
            if (!sid.isEmpty()) {
                lastUndoableSessionId_ = sid;
            }
            if (!undoAvailable_) {
                undoAvailable_ = true;
                emit undoAvailableChanged();
            }
            LiveActionStepItem snap;
            snap.stepId = QStringLiteral("snap-%1").arg(sid);
            snap.stepIndex = 0;
            snap.controlTier = 0;
            snap.toolName = QStringLiteral("btrfs_ro_snapshot");
            snap.ringLevel = 2;
            snap.summary = QStringLiteral("BTRFS RO Snapshot #%1").arg(sid);
            snap.status = QStringLiteral("done");
            snap.latencyMs = jsonInt(payloadObj, QStringLiteral("latencyMs"), QStringLiteral("latency_ms"), 6);
            snap.isSnapshot = true;
            liveStepsModel_.upsertStep(snap);
            return;
        }
        if (resultTag == QStringLiteral("sentinel_events") && payloadVal.isArray()) {
            const QJsonArray events = payloadVal.toArray();
            if (!events.isEmpty() && events.first().isObject()) {
                applySentinelAlert(events.first().toObject());
            }
            return;
        }
    }

    dispatchCommonHudEvent(frame);
}

void IpcClient::dispatchCommonHudEvent(const QJsonObject &frame) {
    const QString ev = jsonString(frame, QStringLiteral("event"), QStringLiteral("type"));
    const QJsonObject data = frame.contains(QStringLiteral("data")) && frame.value(QStringLiteral("data")).isObject()
        ? frame.value(QStringLiteral("data")).toObject()
        : frame;

    if (ev == QStringLiteral("ai_mode_changed") || ev == QStringLiteral("ai_mode_state")) {
        const QString rawState = jsonString(data, QStringLiteral("state"), QStringLiteral("ai_mode_state"), aiModeState_);
        const QString normalized = normalizeAiModeState(rawState);
        const bool enabled = (normalized != QStringLiteral("DisabledPureOs"));
        applyAiModeState(normalized, enabled);

        const QString model = jsonString(data, QStringLiteral("activeModel"), QStringLiteral("active_model"));
        if (!model.isEmpty() && model != activeModelName_) {
            activeModelName_ = model;
            emit activeModelNameChanged();
        }
        return;
    }

    if (ev == QStringLiteral("security_profile_changed")) {
        const QString mode = jsonString(data, QStringLiteral("mode"), QStringLiteral("profile"), securityProfile_);
        applySecurityProfile(mode);
        return;
    }

    if (ev == QStringLiteral("ram_telemetry")) {
        const double usedMb = jsonDouble(data, QStringLiteral("usedMb"), QStringLiteral("used_mb"), 0.0);
        const double totalMb = jsonDouble(data, QStringLiteral("totalMb"), QStringLiteral("total_mb"), 0.0);
        if (totalMb > 0.0) {
            daemonProvidedRam_ = true;
            const QString formatted = QStringLiteral("RAM %1/%2G")
                                          .arg(usedMb / 1024.0, 0, 'f', 1)
                                          .arg(std::round(totalMb / 1024.0), 0, 'f', 0);
            if (formatted != ramUsageLabel_) {
                ramUsageLabel_ = formatted;
                emit ramUsageLabelChanged();
            }
        }
        return;
    }

    if (ev == QStringLiteral("voice_update")) {
        onVoiceFrame(data);
        return;
    }

    if (ev == QStringLiteral("action_step_updated") || ev == QStringLiteral("live_action_step")) {
        const QString sid = jsonString(data, QStringLiteral("sessionId"), QStringLiteral("session_id"));
        if (!sid.isEmpty() && sid != currentSessionId_) {
            currentSessionId_ = sid;
            lastUndoableSessionId_ = sid;
            liveStepsModel_.clear();
            sessionPaused_ = false;
            emit sessionPausedChanged();
            emit currentSessionIdChanged();
        }

        LiveActionStepItem item;
        item.stepIndex = jsonInt(data, QStringLiteral("stepIndex"), QStringLiteral("step_index"), 0);
        item.stepId = jsonString(data, QStringLiteral("stepId"), QStringLiteral("step_id"),
                                 QStringLiteral("%1-%2").arg(currentSessionId_).arg(item.stepIndex));
        item.controlTier = jsonInt(data, QStringLiteral("controlTier"), QStringLiteral("control_tier"), 1);
        item.toolName = jsonString(data, QStringLiteral("toolName"), QStringLiteral("tool_name"));
        item.ringLevel = parseRingLevel(
            data.contains(QStringLiteral("ring_level")) ? data.value(QStringLiteral("ring_level"))
                                                        : data.value(QStringLiteral("ringLevel")),
            1);
        item.summary = jsonString(data, QStringLiteral("label"), QStringLiteral("summary"), item.toolName);
        item.status = normalizeStepStatus(jsonString(data, QStringLiteral("status"), QStringLiteral("status"), QStringLiteral("running")));
        item.latencyMs = jsonInt(data, QStringLiteral("latencyMs"), QStringLiteral("latency_ms"), 0);
        item.isSnapshot = jsonBool(data, QStringLiteral("isSnapshot"), QStringLiteral("is_snapshot"),
                                   item.toolName.contains(QStringLiteral("snapshot"), Qt::CaseInsensitive)
                                       || item.summary.contains(QStringLiteral("BTRFS"), Qt::CaseInsensitive));
        liveStepsModel_.upsertStep(item);

        if (item.isSnapshot && !undoAvailable_) {
            undoAvailable_ = true;
            emit undoAvailableChanged();
        }
        if (item.controlTier == 3 && item.status == QStringLiteral("running")) {
            tier3State_ = QStringLiteral("Aktif");
            emit tier3StateChanged();
        }
        return;
    }

    if (ev == QStringLiteral("theme_updated") || ev == QStringLiteral("theme_tokens")) {
        if (themeModel_ != nullptr) {
            const QJsonObject tokens = data.contains(QStringLiteral("tokens")) && data.value(QStringLiteral("tokens")).isObject()
                ? data.value(QStringLiteral("tokens")).toObject()
                : data;
            themeModel_->applyTokensJson(tokens);
        }
        return;
    }

    if (ev == QStringLiteral("cursor_aura_update") || ev == QStringLiteral("cursor_aura")) {
        const bool wasOverlay = cursorOverlayVisible();
        const bool active = jsonBool(data, QStringLiteral("active"), QStringLiteral("cursor_aura_active"), true);
        const double x = jsonDouble(data, QStringLiteral("x"), QStringLiteral("cursor_x"), cursorX_);
        const double y = jsonDouble(data, QStringLiteral("y"), QStringLiteral("cursor_y"), cursorY_);

        if (cursorAuraActive_ != active) {
            cursorAuraActive_ = active;
            emit cursorAuraActiveChanged();
        }
        if (!qFuzzyCompare(cursorX_, x)) {
            cursorX_ = x;
            emit cursorXChanged();
        }
        if (!qFuzzyCompare(cursorY_, y)) {
            cursorY_ = y;
            emit cursorYChanged();
        }
        const QString nextTier3 = active ? QStringLiteral("Aktif") : QStringLiteral("Siaga");
        if (tier3State_ != nextTier3) {
            tier3State_ = nextTier3;
            emit tier3StateChanged();
        }
        if (wasOverlay != cursorOverlayVisible()) {
            emit cursorOverlayVisibleChanged();
        }
        return;
    }

    if (ev == QStringLiteral("visual_clarification_requested") || ev == QStringLiteral("clarify_visual")) {
        applyClarificationPayload(data);
        return;
    }

    if (ev == QStringLiteral("clarification_resolved")) {
        dismissClarification();
        return;
    }

    if (ev == QStringLiteral("ring3_prompt_requested") || ev == QStringLiteral("ring3_permission_prompt")) {
        applyRing3Prompt(data);
        return;
    }

    if (ev == QStringLiteral("sentinel_alert") || ev == QStringLiteral("security_event")) {
        applySentinelAlert(data);
        return;
    }

    if (ev == QStringLiteral("human_yield")) {
        const bool yielded = jsonBool(data, QStringLiteral("yielded"), QStringLiteral("yielded"), true);
        if (yielded) {
            const bool wasOverlay = cursorOverlayVisible();
            cursorAuraActive_ = false;
            tier3State_ = QStringLiteral("Yield");
            sessionPaused_ = true;
            emit cursorAuraActiveChanged();
            emit tier3StateChanged();
            emit sessionPausedChanged();
            if (wasOverlay != cursorOverlayVisible()) {
                emit cursorOverlayVisibleChanged();
            }
        }
        return;
    }

    if (ev == QStringLiteral("creator_auto_yield")) {
        const bool yieldOn = jsonBool(data, QStringLiteral("active"), QStringLiteral("enabled"), false);
        if (creatorYieldActive_ != yieldOn) {
            creatorYieldActive_ = yieldOn;
            emit creatorYieldActiveChanged();
        }
        if (themeModel_ != nullptr) {
            themeModel_->setCreatorYieldBlurSuspended(yieldOn);
        }
        return;
    }

    if (ev == QStringLiteral("hud:toggle_text_intent") || ev == QStringLiteral("focus_text_intent")) {
        setTextInputActive(true);
        return;
    }

    if (frame.contains(QStringLiteral("ram_usage_label")) || frame.contains(QStringLiteral("ramUsageLabel"))) {
        const QString label = jsonString(frame, QStringLiteral("ramUsageLabel"), QStringLiteral("ram_usage_label"));
        if (!label.isEmpty() && label != ramUsageLabel_) {
            daemonProvidedRam_ = true;
            ramUsageLabel_ = label;
            emit ramUsageLabelChanged();
        }
    }
}

void IpcClient::applyAiModeState(const QString &modeState, bool enabled) {
    if (aiEnabled_ != enabled) {
        aiEnabled_ = enabled;
        emit aiEnabledChanged();
    }
    if (aiModeState_ != modeState) {
        aiModeState_ = modeState;
        emit aiModeStateChanged();
    }
    if (!enabled) {
        voiceState_ = QStringLiteral("disabled");
        tier3State_ = QStringLiteral("Nonaktif");
        emit voiceStateChanged();
        emit tier3StateChanged();
    } else if (voiceState_ == QStringLiteral("disabled")) {
        voiceState_ = QStringLiteral("idle");
        tier3State_ = QStringLiteral("Siaga");
        emit voiceStateChanged();
        emit tier3StateChanged();
    }
}

void IpcClient::applySecurityProfile(const QString &profile) {
    if (!profile.isEmpty() && profile != securityProfile_) {
        securityProfile_ = profile;
        emit securityProfileChanged();
    }
}

void IpcClient::applyRing3Prompt(const QJsonObject &payload) {
    const bool wasModal = hasActiveModal();
    const int ttl = std::clamp(jsonInt(payload, QStringLiteral("ttlSeconds"), QStringLiteral("ttl_seconds"), 30), 5, 120);

    // Extract nested ToolCall & TaintContext matching crates/lirai-proto/src/hud.rs Ring3PermissionPrompt
    QString toolName = jsonString(payload, QStringLiteral("toolName"), QStringLiteral("tool_name"));
    QString commandSummary = jsonString(payload, QStringLiteral("description"), QStringLiteral("command_summary"));
    if (payload.contains(QStringLiteral("tool_call")) && payload.value(QStringLiteral("tool_call")).isObject()) {
        const QJsonObject tc = payload.value(QStringLiteral("tool_call")).toObject();
        if (toolName.isEmpty()) {
            toolName = tc.value(QStringLiteral("tool")).toString(QStringLiteral("SysExecPrivileged"));
        }
        if (commandSummary.isEmpty() && tc.contains(QStringLiteral("args"))) {
            commandSummary = QString::fromUtf8(
                QJsonDocument(tc.value(QStringLiteral("args")).toObject()).toJson(QJsonDocument::Compact));
        }
    }

    bool isTainted = jsonBool(payload, QStringLiteral("isTainted"), QStringLiteral("is_tainted"), false);
    QStringList taintSources = jsonStringList(payload, QStringLiteral("taintSources"), QStringLiteral("taint_sources"));
    if (payload.contains(QStringLiteral("taint")) && payload.value(QStringLiteral("taint")).isObject()) {
        const QJsonObject taintObj = payload.value(QStringLiteral("taint")).toObject();
        isTainted = jsonBool(taintObj, QStringLiteral("isTainted"), QStringLiteral("is_tainted"), isTainted);
        if (taintSources.isEmpty()) {
            taintSources = jsonStringList(taintObj, QStringLiteral("sources"), QStringLiteral("sources"));
        }
    }

    pendingPermission_ = QVariantMap{
        {QStringLiteral("active"), true},
        {QStringLiteral("requestId"), jsonString(payload, QStringLiteral("requestId"), QStringLiteral("request_id"),
                                                 QStringLiteral("req-%1").arg(QDateTime::currentMSecsSinceEpoch()))},
        {QStringLiteral("sessionId"), jsonString(payload, QStringLiteral("sessionId"), QStringLiteral("session_id"), currentSessionId_)},
        {QStringLiteral("ringLevel"), 3},
        {QStringLiteral("actionTitle"), jsonString(payload, QStringLiteral("title"), QStringLiteral("action_title"),
                                                   QStringLiteral("Konfirmasi Aksi Kritis Ring 3"))},
        {QStringLiteral("toolName"), toolName.isEmpty() ? QStringLiteral("SysExecPrivileged") : toolName},
        {QStringLiteral("commandSummary"), commandSummary},
        {QStringLiteral("affectedPaths"), jsonStringList(payload, QStringLiteral("affectedPaths"), QStringLiteral("affected_paths"))},
        {QStringLiteral("isTainted"), isTainted},
        {QStringLiteral("taintSources"), taintSources},
        {QStringLiteral("challengeToken"), jsonString(payload, QStringLiteral("challengeToken"), QStringLiteral("challenge_token"))},
        {QStringLiteral("ttlSeconds"), ttl},
        {QStringLiteral("remainingSeconds"), ttl},
    };

    hasPhysicalPress_ = false;
    hasVerifiedPhysicalRelease_ = false;
    permissionTtlTimer_.start();

    emit pendingPermissionChanged();
    if (wasModal != hasActiveModal()) {
        emit hasActiveModalChanged();
    }
}

void IpcClient::applySentinelAlert(const QJsonObject &payload) {
    const QString incomingId = jsonString(payload, QStringLiteral("id"), QStringLiteral("alert_id"),
                                          QStringLiteral("sec-%1").arg(QDateTime::currentMSecsSinceEpoch()));
    if (!incomingId.isEmpty() && incomingId == lastDismissedAlertId_) {
        return;
    }

    const bool wasModal = hasActiveModal();
    sentinelAlert_ = QVariantMap{
        {QStringLiteral("active"), true},
        {QStringLiteral("alertId"), incomingId},
        {QStringLiteral("severity"), jsonString(payload, QStringLiteral("severity"), QStringLiteral("severity"), QStringLiteral("critical"))},
        {QStringLiteral("source"), jsonString(payload, QStringLiteral("source"), QStringLiteral("source"), QStringLiteral("lirai-sentinel"))},
        {QStringLiteral("description"), jsonString(payload, QStringLiteral("description"), QStringLiteral("description"))},
        {QStringLiteral("actionTaken"), jsonString(payload, QStringLiteral("actionTaken"), QStringLiteral("action_taken"), QStringLiteral("Blocked"))},
        {QStringLiteral("timestamp"), jsonString(payload, QStringLiteral("createdAt"), QStringLiteral("created_at"),
                                                 QDateTime::currentDateTime().toString(Qt::ISODate))},
    };

    emit sentinelAlertChanged();
    if (wasModal != hasActiveModal()) {
        emit hasActiveModalChanged();
    }
}

void IpcClient::applyClarificationPayload(const QJsonObject &payload) {
    const bool wasOverlay = cursorOverlayVisible();
    clarificationBox_ = QVariantMap{
        {QStringLiteral("visible"), true},
        {QStringLiteral("x"), jsonInt(payload, QStringLiteral("x"), QStringLiteral("box_x"), 0)},
        {QStringLiteral("y"), jsonInt(payload, QStringLiteral("y"), QStringLiteral("box_y"), 0)},
        {QStringLiteral("width"), std::max(48, jsonInt(payload, QStringLiteral("width"), QStringLiteral("box_width"), 180))},
        {QStringLiteral("height"), std::max(32, jsonInt(payload, QStringLiteral("height"), QStringLiteral("box_height"), 52))},
        {QStringLiteral("confidence"), std::clamp(jsonDouble(payload, QStringLiteral("confidence"), QStringLiteral("confidence"), 0.54), 0.0, 1.0)},
        {QStringLiteral("question"), jsonString(payload, QStringLiteral("question"), QStringLiteral("question"),
                                                QStringLiteral("Apakah tombol ini yang ingin Anda klik?"))},
        {QStringLiteral("targetLabel"), jsonString(payload, QStringLiteral("targetLabel"), QStringLiteral("target_label"))},
    };

    emit clarificationBoxChanged();
    if (wasOverlay != cursorOverlayVisible()) {
        emit cursorOverlayVisibleChanged();
    }
}

void IpcClient::clearPendingPermission() {
    const bool wasModal = hasActiveModal();
    permissionTtlTimer_.stop();
    pendingPermission_[QStringLiteral("active")] = false;
    pendingPermission_[QStringLiteral("remainingSeconds")] = 0;
    hasPhysicalPress_ = false;
    hasVerifiedPhysicalRelease_ = false;
    awaitingNonceRequestId_.clear();
    awaitingNonceSessionId_.clear();

    emit pendingPermissionChanged();
    if (wasModal != hasActiveModal()) {
        emit hasActiveModalChanged();
    }
}

void IpcClient::tickPermissionCountdown() {
    if (!pendingPermission_.value(QStringLiteral("active")).toBool()) {
        permissionTtlTimer_.stop();
        return;
    }
    const int nextRemaining = pendingPermission_.value(QStringLiteral("remainingSeconds")).toInt() - 1;
    if (nextRemaining <= 0) {
        const QString reqId = pendingPermission_.value(QStringLiteral("requestId")).toString();
        denyRing3(reqId);
        return;
    }
    pendingPermission_[QStringLiteral("remainingSeconds")] = nextRemaining;
    emit pendingPermissionChanged();
}

void IpcClient::refreshLocalRamUsage() {
    if (daemonProvidedRam_) {
        return;
    }
#ifdef Q_OS_LINUX
    QFile meminfo(QStringLiteral("/proc/meminfo"));
    if (!meminfo.open(QIODevice::ReadOnly | QIODevice::Text)) {
        return;
    }
    quint64 memTotalKb = 0;
    quint64 memAvailableKb = 0;
    QTextStream stream(&meminfo);
    while (!stream.atEnd()) {
        const QString line = stream.readLine();
        if (line.startsWith(QStringLiteral("MemTotal:"))) {
            memTotalKb = line.section(QLatin1Char(' '), 1, 1, QString::SectionSkipEmpty).toULongLong();
        } else if (line.startsWith(QStringLiteral("MemAvailable:"))) {
            memAvailableKb = line.section(QLatin1Char(' '), 1, 1, QString::SectionSkipEmpty).toULongLong();
        }
        if (memTotalKb > 0 && memAvailableKb > 0) {
            break;
        }
    }
    if (memTotalKb > 0 && memAvailableKb <= memTotalKb) {
        const double totalGb = static_cast<double>(memTotalKb) / (1024.0 * 1024.0);
        const double usedGb = static_cast<double>(memTotalKb - memAvailableKb) / (1024.0 * 1024.0);
        const QString formatted = QStringLiteral("RAM %1/%2G")
                                      .arg(usedGb, 0, 'f', 1)
                                      .arg(std::round(totalGb), 0, 'f', 0);
        if (formatted != ramUsageLabel_) {
            ramUsageLabel_ = formatted;
            emit ramUsageLabelChanged();
        }
    }
#endif
}

} // namespace lirai
