import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

Window {
    id: permissionWindow
    visible: false
    width: Screen.width
    height: Screen.height
    color: "transparent"
    title: "Lirai Ring 3 Confirmation & Sentinel"

    property string securityFeedback: ""
    property bool feedbackIsError: false

    Connections {
        target: ipcClient
        function onRing3Feedback(message, rejected) {
            permissionWindow.securityFeedback = message
            permissionWindow.feedbackIsError = rejected
        }
        function onPendingPermissionChanged() {
            if (!ipcClient.pendingPermission.active) {
                permissionWindow.securityFeedback = ""
                permissionWindow.feedbackIsError = false
            }
        }
    }

    // Modal backdrop scrim (captures exclusive keyboard; Escape safely denies Ring 3!)
    Rectangle {
        id: modalScrim
        anchors.fill: parent
        color: "#BD060A14"
        focus: true

        Keys.onEscapePressed: {
            if (ipcClient.pendingPermission.active) {
                ipcClient.denyRing3(ipcClient.pendingPermission.requestId)
            } else if (ipcClient.sentinelAlert.active) {
                ipcClient.dismissSentinelAlert(ipcClient.sentinelAlert.alertId)
            }
        }

        // Block Return/Space from ever approving Ring 3 programmatically via keyboard
        Keys.onReturnPressed: function(event) { event.accepted = true }
        Keys.onEnterPressed: function(event) { event.accepted = true }
        Keys.onSpacePressed: function(event) { event.accepted = true }

        ColumnLayout {
            anchors.centerIn: parent
            width: Math.min(580, parent.width - 48)
            spacing: 14

            // ================================================================
            // Sentinel Threat Alert Banner
            // ================================================================
            Rectangle {
                id: sentinelBanner
                visible: Boolean(ipcClient.sentinelAlert.active)
                Layout.fillWidth: true
                implicitHeight: sentinelCol.implicitHeight + 28
                radius: Math.max(theme.cornerRadius, 14)
                color: Qt.rgba(theme.danger.r, theme.danger.g, theme.danger.b, 0.22)
                border.width: 2
                border.color: theme.danger

                ColumnLayout {
                    id: sentinelCol
                    anchors.fill: parent
                    anchors.margins: 14
                    spacing: 8

                    RowLayout {
                        Layout.fillWidth: true
                        spacing: 8

                        Rectangle {
                            implicitHeight: 22
                            implicitWidth: sevText.implicitWidth + 14
                            radius: 6
                            color: theme.danger

                            Text {
                                id: sevText
                                anchors.centerIn: parent
                                text: "SENTINEL • " + String(ipcClient.sentinelAlert.severity || "HIGH").toUpperCase()
                                color: "#FFFFFF"
                                font.pixelSize: 11
                                font.weight: Font.Bold
                            }
                        }

                        Text {
                            Layout.fillWidth: true
                            text: String(ipcClient.sentinelAlert.source || "lirai-sentinel")
                            color: theme.textPrimary
                            font.pixelSize: 12
                            font.weight: Font.DemiBold
                            elide: Text.ElideRight
                        }

                        Text {
                            text: String(ipcClient.sentinelAlert.actionTaken || "Blocked")
                            color: theme.warning
                            font.pixelSize: 11
                            font.family: "JetBrains Mono, monospace"
                        }
                    }

                    Text {
                        Layout.fillWidth: true
                        wrapMode: Text.WordWrap
                        text: String(ipcClient.sentinelAlert.description || "Anomali keamanan terdeteksi oleh Lirai Sentinel.")
                        color: theme.textPrimary
                        font.pixelSize: 13
                    }

                    RowLayout {
                        Layout.fillWidth: true

                        Item { Layout.fillWidth: true }

                        Rectangle {
                            implicitHeight: 30
                            implicitWidth: ackSentinelText.implicitWidth + 24
                            radius: 8
                            color: ackSentinelMouse.containsMouse ? theme.danger : Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.7)
                            border.width: 1
                            border.color: theme.danger

                            Text {
                                id: ackSentinelText
                                anchors.centerIn: parent
                                text: "Tutup Peringatan"
                                color: theme.textPrimary
                                font.pixelSize: 12
                                font.weight: Font.DemiBold
                            }

                            MouseArea {
                                id: ackSentinelMouse
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onClicked: ipcClient.dismissSentinelAlert(String(ipcClient.sentinelAlert.alertId || ""))
                            }
                        }
                    }
                }
            }

            // ================================================================
            // Ring 3 Physical Confirmation Dialog (One-Time physical_nonce + 30s TTL)
            // ================================================================
            Rectangle {
                id: ring3Card
                visible: Boolean(ipcClient.pendingPermission.active)
                Layout.fillWidth: true
                implicitHeight: ring3Col.implicitHeight + 36
                radius: Math.max(theme.cornerRadius, 16)
                color: theme.surfaceGlass
                border.width: 2
                border.color: Boolean(ipcClient.pendingPermission.isTainted) ? theme.danger : theme.accent

                Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                Behavior on border.color { ColorAnimation { duration: theme.transitionMs } }

                ColumnLayout {
                    id: ring3Col
                    anchors.fill: parent
                    anchors.margins: 18
                    spacing: 12

                    // Top row: Ring 3 badge + TTL seconds countdown
                    RowLayout {
                        Layout.fillWidth: true
                        spacing: 10

                        Rectangle {
                            implicitHeight: 24
                            implicitWidth: ringBadgeLabel.implicitWidth + 16
                            radius: 6
                            color: Qt.rgba(theme.danger.r, theme.danger.g, theme.danger.b, 0.25)
                            border.width: 1
                            border.color: theme.danger

                            Text {
                                id: ringBadgeLabel
                                anchors.centerIn: parent
                                text: "RING 3 • KONFIRMASI FISIK ONE-TIME NONCE"
                                color: theme.textPrimary
                                font.pixelSize: 11
                                font.weight: Font.Bold
                            }
                        }

                        Item { Layout.fillWidth: true }

                        Text {
                            text: "TTL " + Number(ipcClient.pendingPermission.remainingSeconds || 0) + " dtk"
                            color: Number(ipcClient.pendingPermission.remainingSeconds || 0) <= 10 ? theme.danger : theme.warning
                            font.pixelSize: 13
                            font.weight: Font.Bold
                            font.family: "JetBrains Mono, monospace"
                        }
                    }

                    // 30s TTL progress bar
                    Rectangle {
                        Layout.fillWidth: true
                        height: 6
                        radius: 3
                        color: Qt.rgba(theme.border.r, theme.border.g, theme.border.b, 0.45)

                        Rectangle {
                            anchors.left: parent.left
                            anchors.top: parent.top
                            anchors.bottom: parent.bottom
                            radius: 3
                            width: {
                                var total = Math.max(1, Number(ipcClient.pendingPermission.ttlSeconds || 30))
                                var rem = Math.max(0, Number(ipcClient.pendingPermission.remainingSeconds || 0))
                                return parent.width * Math.min(1.0, rem / total)
                            }
                            color: Number(ipcClient.pendingPermission.remainingSeconds || 0) <= 10 ? theme.danger : theme.accent

                            Behavior on width { NumberAnimation { duration: 250; easing.type: Easing.Linear } }
                        }
                    }

                    // Action Title & Tool Name
                    Text {
                        Layout.fillWidth: true
                        wrapMode: Text.WordWrap
                        text: String(ipcClient.pendingPermission.actionTitle || "Konfirmasi Aksi Kritis Ring 3")
                        color: theme.textPrimary
                        font.pixelSize: 16
                        font.weight: Font.Bold
                    }

                    // Exact Tool + Command summary + Affected Paths
                    Rectangle {
                        Layout.fillWidth: true
                        implicitHeight: detailCol.implicitHeight + 18
                        radius: 10
                        color: Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.72)
                        border.width: 1
                        border.color: theme.border

                        ColumnLayout {
                            id: detailCol
                            anchors.fill: parent
                            anchors.margins: 10
                            spacing: 6

                            Text {
                                Layout.fillWidth: true
                                text: "Tool: " + String(ipcClient.pendingPermission.toolName || "-")
                                color: theme.accent
                                font.pixelSize: 12
                                font.weight: Font.DemiBold
                                font.family: "JetBrains Mono, monospace"
                            }

                            Text {
                                visible: String(ipcClient.pendingPermission.commandSummary || "").length > 0
                                Layout.fillWidth: true
                                wrapMode: Text.WordWrap
                                text: String(ipcClient.pendingPermission.commandSummary || "")
                                color: theme.textPrimary
                                font.pixelSize: 12
                                font.family: "JetBrains Mono, monospace"
                            }

                            Repeater {
                                model: ipcClient.pendingPermission.affectedPaths || []

                                delegate: Text {
                                    required property var modelData
                                    Layout.fillWidth: true
                                    elide: Text.ElideMiddle
                                    text: "• " + String(modelData)
                                    color: theme.textSecondary
                                    font.pixelSize: 11
                                    font.family: "JetBrains Mono, monospace"
                                }
                            }
                        }
                    }

                    // Taint Alert Box (Anti-Prompt Injection warning)
                    Rectangle {
                        visible: Boolean(ipcClient.pendingPermission.isTainted)
                        Layout.fillWidth: true
                        implicitHeight: taintCol.implicitHeight + 16
                        radius: 10
                        color: Qt.rgba(theme.danger.r, theme.danger.g, theme.danger.b, 0.20)
                        border.width: 1
                        border.color: theme.danger

                        ColumnLayout {
                            id: taintCol
                            anchors.fill: parent
                            anchors.margins: 8
                            spacing: 4

                            Text {
                                Layout.fillWidth: true
                                text: "⚠ PERINGATAN TAINT: Sesi ini membaca data eksternal tak tepercaya!"
                                color: theme.danger
                                font.pixelSize: 12
                                font.weight: Font.Bold
                                wrapMode: Text.WordWrap
                            }

                            Text {
                                Layout.fillWidth: true
                                wrapMode: Text.WordWrap
                                text: "Sumber: " + (ipcClient.pendingPermission.taintSources && ipcClient.pendingPermission.taintSources.length > 0
                                    ? ipcClient.pendingPermission.taintSources.join(", ")
                                    : "Sumber eksternal")
                                color: theme.textPrimary
                                font.pixelSize: 11
                                font.family: "JetBrains Mono, monospace"
                            }
                        }
                    }

                    // Physical-click verification feedback strip
                    Text {
                        visible: permissionWindow.securityFeedback.length > 0
                        Layout.fillWidth: true
                        wrapMode: Text.WordWrap
                        text: permissionWindow.securityFeedback
                        color: permissionWindow.feedbackIsError ? theme.danger : theme.success
                        font.pixelSize: 11
                        font.weight: Font.Medium
                    }

                    // Anti-automated physical pointer confirmation controls
                    RowLayout {
                        Layout.fillWidth: true
                        spacing: 12

                        // Deny button
                        Rectangle {
                            Layout.fillWidth: true
                            implicitHeight: 42
                            radius: 10
                            color: denyMouse.containsMouse
                                ? Qt.rgba(theme.border.r, theme.border.g, theme.border.b, 0.55)
                                : Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.65)
                            border.width: 1
                            border.color: theme.border

                            Text {
                                anchors.centerIn: parent
                                text: "Tolak (Esc)"
                                color: theme.textPrimary
                                font.pixelSize: 13
                                font.weight: Font.DemiBold
                            }

                            MouseArea {
                                id: denyMouse
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onClicked: ipcClient.denyRing3(String(ipcClient.pendingPermission.requestId || ""))
                            }
                        }

                        // Explicit physical mouse confirmation button (requires genuine press + release inside bounds)
                        Rectangle {
                            id: physicalApproveBtn
                            property bool physicallyArmed: false

                            Layout.fillWidth: true
                            implicitHeight: 42
                            radius: 10
                            color: physicalApproveBtn.physicallyArmed
                                ? theme.success
                                : (approveMouse.containsMouse
                                    ? Qt.rgba(theme.success.r, theme.success.g, theme.success.b, 0.32)
                                    : Qt.rgba(theme.success.r, theme.success.g, theme.success.b, 0.18))
                            border.width: 2
                            border.color: theme.success

                            Behavior on color { ColorAnimation { duration: 100 } }

                            Text {
                                anchors.centerIn: parent
                                text: physicalApproveBtn.physicallyArmed
                                    ? "Lepas Klik untuk Terbitkan Nonce..."
                                    : "Klik Fisik: Izinkan Ring 3"
                                color: theme.textPrimary
                                font.pixelSize: 13
                                font.weight: Font.Bold
                            }

                            MouseArea {
                                id: approveMouse
                                anchors.fill: parent
                                hoverEnabled: true
                                acceptedButtons: Qt.LeftButton
                                cursorShape: Qt.PointingHandCursor

                                onPressed: function(mouse) {
                                    if (mouse.button === Qt.LeftButton) {
                                        physicalApproveBtn.physicallyArmed = true
                                    }
                                }
                                onCanceled: {
                                    physicalApproveBtn.physicallyArmed = false
                                }
                                onReleased: function(mouse) {
                                    var wasArmed = physicalApproveBtn.physicallyArmed
                                    physicalApproveBtn.physicallyArmed = false
                                    if (wasArmed && containsMouse && mouse.button === Qt.LeftButton) {
                                        ipcClient.approveRing3WithPhysicalClick(
                                            String(ipcClient.pendingPermission.requestId || ""))
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
