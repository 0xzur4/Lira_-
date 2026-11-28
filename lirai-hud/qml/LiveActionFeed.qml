import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

Window {
    id: feedWindow
    visible: false
    width: 384
    height: Math.min(368, Math.max(176, 114 + ipcClient.liveStepsModel.count * 38))
    color: "transparent"
    title: "Lirai LiveActionFeed"

    function statusGlyph(stepStatus) {
        if (stepStatus === "done") {
            return "[✓]"
        }
        if (stepStatus === "failed") {
            return "[!]"
        }
        if (stepStatus === "paused") {
            return "[⏸]"
        }
        return "[▶]"
    }

    function statusColor(stepStatus) {
        if (stepStatus === "done") {
            return theme.success
        }
        if (stepStatus === "failed") {
            return theme.danger
        }
        if (stepStatus === "paused") {
            return theme.warning
        }
        return theme.accent
    }

    function stepPrefix(isSnapshot, controlTier, summaryText) {
        if (isSnapshot || controlTier === 0) {
            return ""
        }
        if (summaryText && String(summaryText).indexOf("Tier ") === 0) {
            return ""
        }
        return "Tier " + controlTier + ": "
    }

    Rectangle {
        id: feedContainer
        anchors.fill: parent
        radius: Math.max(theme.cornerRadius, 14)
        color: theme.surfaceGlass
        border.width: 1
        border.color: theme.border

        Behavior on color { ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic } }
        Behavior on border.color { ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic } }

        ColumnLayout {
            anchors.fill: parent
            anchors.margins: 12
            spacing: 8

            // Header: LIVE ACTION FEED (Sesi #ID)
            RowLayout {
                Layout.fillWidth: true
                spacing: 8

                Rectangle {
                    width: 8
                    height: 8
                    radius: 4
                    color: ipcClient.sessionPaused ? theme.warning : theme.accent
                }

                Text {
                    text: "LIVE ACTION FEED"
                    color: theme.textPrimary
                    font.pixelSize: 12
                    font.weight: Font.Bold
                    font.letterSpacing: 0.6
                    Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                }

                Rectangle {
                    implicitHeight: 20
                    implicitWidth: sessionBadgeText.implicitWidth + 12
                    radius: 6
                    color: theme.accentSoft
                    border.width: 1
                    border.color: theme.accent

                    Text {
                        id: sessionBadgeText
                        anchors.centerIn: parent
                        text: "Sesi #" + (ipcClient.currentSessionId.length > 0 ? ipcClient.currentSessionId : "-")
                        color: theme.textPrimary
                        font.pixelSize: 10
                        font.family: "JetBrains Mono, monospace"
                    }
                }

                Item { Layout.fillWidth: true }
            }

            Rectangle {
                Layout.fillWidth: true
                height: 1
                color: theme.border
                opacity: 0.55
            }

            // Live Step List
            ListView {
                id: stepsList
                Layout.fillWidth: true
                Layout.fillHeight: true
                clip: true
                spacing: 6
                model: ipcClient.liveStepsModel

                onCountChanged: {
                    if (count > 0) {
                        positionViewAtEnd()
                    }
                }

                delegate: Rectangle {
                    id: stepRow
                    required property string stepId
                    required property int stepIndex
                    required property int controlTier
                    required property string toolName
                    required property int ringLevel
                    required property string summary
                    required property string status
                    required property int latencyMs
                    required property bool isSnapshot

                    width: stepsList.width
                    height: 32
                    radius: 8
                    color: Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.42)
                    border.width: 1
                    border.color: stepRow.status === "running" ? theme.accent : theme.border

                    RowLayout {
                        anchors.fill: parent
                        anchors.leftMargin: 8
                        anchors.rightMargin: 8
                        spacing: 6

                        Text {
                            text: feedWindow.statusGlyph(stepRow.status)
                            color: feedWindow.statusColor(stepRow.status)
                            font.pixelSize: 11
                            font.weight: Font.Bold
                            font.family: "JetBrains Mono, monospace"
                        }

                        Text {
                            Layout.fillWidth: true
                            elide: Text.ElideRight
                            text: feedWindow.stepPrefix(stepRow.isSnapshot, stepRow.controlTier, stepRow.summary) + stepRow.summary
                            color: theme.textPrimary
                            font.pixelSize: 11
                            font.weight: stepRow.status === "running" ? Font.DemiBold : Font.Normal
                        }

                        Rectangle {
                            visible: stepRow.latencyMs > 0
                            implicitHeight: 18
                            implicitWidth: latencyText.implicitWidth + 10
                            radius: 5
                            color: Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.65)
                            border.width: 1
                            border.color: theme.border

                            Text {
                                id: latencyText
                                anchors.centerIn: parent
                                text: stepRow.latencyMs + " ms"
                                color: theme.textSecondary
                                font.pixelSize: 10
                                font.family: "JetBrains Mono, monospace"
                            }
                        }
                    }
                }
            }

            // Footer Action Controls: [⏸ Pause] [✋ Ambil Alih] [↺ Undo]
            RowLayout {
                Layout.fillWidth: true
                spacing: 8

                // [⏸ Pause] / [▶ Lanjut]
                Rectangle {
                    Layout.fillWidth: true
                    implicitHeight: 30
                    radius: 8
                    color: pauseMouse.containsMouse ? theme.accentSoft : Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.5)
                    border.width: 1
                    border.color: ipcClient.sessionPaused ? theme.warning : theme.border

                    Text {
                        anchors.centerIn: parent
                        text: ipcClient.sessionPaused ? "[▶ Lanjut]" : "[⏸ Pause]"
                        color: theme.textPrimary
                        font.pixelSize: 11
                        font.weight: Font.DemiBold
                    }

                    MouseArea {
                        id: pauseMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: ipcClient.pauseSession()
                    }
                }

                // [✋ Ambil Alih] -> Instant Human Yield
                Rectangle {
                    Layout.fillWidth: true
                    implicitHeight: 30
                    radius: 8
                    color: takeOverMouse.containsMouse
                        ? Qt.rgba(theme.danger.r, theme.danger.g, theme.danger.b, 0.35)
                        : Qt.rgba(theme.danger.r, theme.danger.g, theme.danger.b, 0.18)
                    border.width: 1
                    border.color: theme.danger

                    Text {
                        anchors.centerIn: parent
                        text: "[✋ Ambil Alih]"
                        color: theme.textPrimary
                        font.pixelSize: 11
                        font.weight: Font.Bold
                    }

                    MouseArea {
                        id: takeOverMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: ipcClient.humanTakeOver()
                    }
                }

                // [↺ Undo] -> BTRFS <1s Rollback
                Rectangle {
                    Layout.fillWidth: true
                    implicitHeight: 30
                    radius: 8
                    color: feedUndoMouse.containsMouse ? theme.accentSoft : Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.5)
                    border.width: 1
                    border.color: ipcClient.undoAvailable ? theme.accent : theme.border

                    Text {
                        anchors.centerIn: parent
                        text: "[↺ Undo]"
                        color: theme.textPrimary
                        font.pixelSize: 11
                        font.weight: Font.DemiBold
                    }

                    MouseArea {
                        id: feedUndoMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: ipcClient.triggerLastUndo()
                    }
                }
            }
        }
    }
}
