import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

Window {
    id: topBarWindow
    visible: false
    width: Screen.width
    height: 38
    color: "transparent"
    title: "Lirai TopStatusBar"

    property string currentTime: Qt.formatTime(new Date(), "HH:mm")

    Timer {
        interval: 1000
        running: true
        repeat: true
        onTriggered: topBarWindow.currentTime = Qt.formatTime(new Date(), "HH:mm")
    }

    function shieldLabel() {
        if (ipcClient.securityProfile === "seclab_standard") {
            return "Shield: SecLab Standard"
        }
        if (ipcClient.securityProfile === "seclab_netaudit") {
            return "Shield: SecLab NetAudit"
        }
        return "Shield: Daily🛡"
    }

    function shieldAccentColor() {
        if (ipcClient.securityProfile === "seclab_netaudit") {
            return theme.danger
        }
        if (ipcClient.securityProfile === "seclab_standard") {
            return theme.warning
        }
        return theme.success
    }

    function brainDotColor() {
        if (!ipcClient.aiEnabled) {
            return theme.textSecondary
        }
        if (ipcClient.aiModeState === "Sleeping") {
            return theme.warning
        }
        return ipcClient.brainConnected ? theme.success : theme.danger
    }

    Rectangle {
        id: barSurface
        anchors.fill: parent
        color: theme.surfaceGlass
        border.width: 0

        Behavior on color {
            ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic }
        }

        // Bottom hairline border
        Rectangle {
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.bottom: parent.bottom
            height: 1
            color: theme.border
            opacity: 0.65

            Behavior on color {
                ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic }
            }
        }

        RowLayout {
            anchors.fill: parent
            anchors.leftMargin: 12
            anchors.rightMargin: 12
            spacing: 10

            // [Lirai OS] brand pill -> opens Studio UI dashboard
            Rectangle {
                id: brandPill
                implicitHeight: 26
                implicitWidth: brandLabel.implicitWidth + 18
                radius: Math.min(theme.cornerRadius, 8)
                color: brandMouse.containsMouse ? theme.accentSoft : "transparent"
                border.width: 1
                border.color: brandMouse.containsMouse ? theme.accent : theme.border

                Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                Behavior on border.color { ColorAnimation { duration: theme.transitionMs } }

                Text {
                    id: brandLabel
                    anchors.centerIn: parent
                    text: "[Lirai OS]"
                    color: theme.textPrimary
                    font.pixelSize: 12
                    font.weight: Font.DemiBold
                    font.family: "Inter, Noto Sans, sans-serif"

                    Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                }

                MouseArea {
                    id: brandMouse
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: ipcClient.openStudioUi("models")
                }
            }

            // Live clock
            Text {
                text: topBarWindow.currentTime
                color: theme.textPrimary
                font.pixelSize: 13
                font.weight: Font.Medium
                font.family: "JetBrains Mono, monospace"

                Behavior on color { ColorAnimation { duration: theme.transitionMs } }
            }

            Rectangle {
                width: 1
                height: 16
                color: theme.border
                opacity: 0.6
            }

            // Otak: <model> ●  OR  clean neutral [Aktifkan AI] button in Pure OS Mode
            RowLayout {
                spacing: 6
                visible: ipcClient.aiEnabled

                Rectangle {
                    id: modelPill
                    implicitHeight: 26
                    implicitWidth: modelRow.implicitWidth + 16
                    radius: Math.min(theme.cornerRadius, 8)
                    color: modelMouse.containsMouse ? theme.accentSoft : Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.35)
                    border.width: 1
                    border.color: modelMouse.containsMouse ? theme.accent : theme.border

                    Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                    Behavior on border.color { ColorAnimation { duration: theme.transitionMs } }

                    RowLayout {
                        id: modelRow
                        anchors.centerIn: parent
                        spacing: 6

                        Text {
                            text: "Otak: " + ipcClient.activeModelName
                            color: theme.textPrimary
                            font.pixelSize: 12
                            font.weight: Font.Medium
                            Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                        }

                        Rectangle {
                            width: 8
                            height: 8
                            radius: 4
                            color: topBarWindow.brainDotColor()

                            Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                        }
                    }

                    MouseArea {
                        id: modelMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: ipcClient.openStudioUi("models")
                    }
                }

                // Quick switch to Pure OS Mode (AI Off)
                Rectangle {
                    implicitHeight: 24
                    implicitWidth: aiOffText.implicitWidth + 12
                    radius: 6
                    color: aiOffMouse.containsMouse ? theme.accentSoft : "transparent"
                    border.width: 1
                    border.color: theme.border

                    Text {
                        id: aiOffText
                        anchors.centerIn: parent
                        text: "AI Off"
                        color: theme.textSecondary
                        font.pixelSize: 11
                        Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                    }

                    MouseArea {
                        id: aiOffMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: ipcClient.toggleAiMode()
                    }
                }
            }

            // Pure OS Mode clean neutral [Aktifkan AI] button (Section 2.5B #3)
            Rectangle {
                id: enableAiBtn
                visible: !ipcClient.aiEnabled
                implicitHeight: 26
                implicitWidth: enableAiLabel.implicitWidth + 18
                radius: Math.min(theme.cornerRadius, 8)
                color: enableAiMouse.containsMouse ? theme.accentSoft : Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.45)
                border.width: 1
                border.color: enableAiMouse.containsMouse ? theme.accent : theme.border

                Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                Behavior on border.color { ColorAnimation { duration: theme.transitionMs } }

                Text {
                    id: enableAiLabel
                    anchors.centerIn: parent
                    text: "[Aktifkan AI]"
                    color: theme.textPrimary
                    font.pixelSize: 12
                    font.weight: Font.Medium
                    Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                }

                MouseArea {
                    id: enableAiMouse
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: ipcClient.toggleAiMode()
                }
            }

            // Creator Auto-Yield indicator (DaVinci/Blender/Krita VRAM + blur yield)
            Rectangle {
                visible: ipcClient.creatorYieldActive
                implicitHeight: 24
                implicitWidth: creatorYieldLabel.implicitWidth + 14
                radius: 6
                color: Qt.rgba(theme.warning.r, theme.warning.g, theme.warning.b, 0.2)
                border.width: 1
                border.color: theme.warning

                Text {
                    id: creatorYieldLabel
                    anchors.centerIn: parent
                    text: "Creator Yield"
                    color: theme.textPrimary
                    font.pixelSize: 11
                    font.weight: Font.DemiBold
                }
            }

            Item { Layout.fillWidth: true }

            // Shield: Daily🛡 / SecLab switcher
            RowLayout {
                spacing: 6

                Rectangle {
                    implicitHeight: 26
                    implicitWidth: shieldText.implicitWidth + 16
                    radius: Math.min(theme.cornerRadius, 8)
                    color: shieldMouse.containsMouse ? theme.accentSoft : "transparent"
                    border.width: 1
                    border.color: topBarWindow.shieldAccentColor()

                    Behavior on border.color { ColorAnimation { duration: theme.transitionMs } }

                    Text {
                        id: shieldText
                        anchors.centerIn: parent
                        text: topBarWindow.shieldLabel()
                        color: theme.textPrimary
                        font.pixelSize: 12
                        font.weight: Font.Medium
                        Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                    }

                    MouseArea {
                        id: shieldMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: ipcClient.openStudioUi("seclab")
                    }
                }

                Rectangle {
                    implicitHeight: 26
                    implicitWidth: seclabSwitchText.implicitWidth + 14
                    radius: Math.min(theme.cornerRadius, 8)
                    color: seclabSwitchMouse.containsMouse ? theme.accentSoft : Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.4)
                    border.width: 1
                    border.color: seclabSwitchMouse.containsMouse ? theme.accent : theme.border

                    Behavior on color { ColorAnimation { duration: theme.transitionMs } }

                    Text {
                        id: seclabSwitchText
                        anchors.centerIn: parent
                        text: ipcClient.securityProfile === "daily" ? "[SecLab]" : "[Daily]"
                        color: theme.textSecondary
                        font.pixelSize: 11
                        font.weight: Font.Medium
                        Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                    }

                    MouseArea {
                        id: seclabSwitchMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: {
                            var nextProfile = ipcClient.securityProfile === "daily" ? "seclab_standard" : "daily"
                            ipcClient.switchSecurityProfile(nextProfile)
                        }
                    }
                }

                Rectangle {
                    visible: ipcClient.securityProfile === "seclab_standard"
                    implicitHeight: 26
                    implicitWidth: netAuditText.implicitWidth + 14
                    radius: Math.min(theme.cornerRadius, 8)
                    color: netAuditMouse.containsMouse
                        ? Qt.rgba(theme.danger.r, theme.danger.g, theme.danger.b, 0.3)
                        : Qt.rgba(theme.danger.r, theme.danger.g, theme.danger.b, 0.14)
                    border.width: 1
                    border.color: theme.danger

                    Text {
                        id: netAuditText
                        anchors.centerIn: parent
                        text: "[NetAudit R3]"
                        color: theme.textPrimary
                        font.pixelSize: 11
                        font.weight: Font.DemiBold
                    }

                    MouseArea {
                        id: netAuditMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: ipcClient.switchSecurityProfile("seclab_netaudit")
                    }
                }
            }

            Rectangle {
                width: 1
                height: 16
                color: theme.border
                opacity: 0.6
            }

            // Live RAM usage label (e.g. RAM 3.1/8G)
            Text {
                text: ipcClient.ramUsageLabel
                color: theme.textSecondary
                font.pixelSize: 12
                font.family: "JetBrains Mono, monospace"
                Behavior on color { ColorAnimation { duration: theme.transitionMs } }
            }

            // [↺ Undo] button -> BTRFS <1s session rollback
            Rectangle {
                id: undoBtn
                implicitHeight: 26
                implicitWidth: undoLabel.implicitWidth + 16
                radius: Math.min(theme.cornerRadius, 8)
                color: undoMouse.containsMouse
                    ? theme.accentSoft
                    : (ipcClient.undoAvailable ? Qt.rgba(theme.accent.r, theme.accent.g, theme.accent.b, 0.16) : "transparent")
                border.width: 1
                border.color: ipcClient.undoAvailable || undoMouse.containsMouse ? theme.accent : theme.border

                Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                Behavior on border.color { ColorAnimation { duration: theme.transitionMs } }

                Text {
                    id: undoLabel
                    anchors.centerIn: parent
                    text: "[↺ Undo]"
                    color: theme.textPrimary
                    font.pixelSize: 12
                    font.weight: Font.DemiBold
                    Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                }

                MouseArea {
                    id: undoMouse
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: ipcClient.triggerLastUndo()
                }
            }
        }
    }
}
