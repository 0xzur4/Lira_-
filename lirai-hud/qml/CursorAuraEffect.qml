import QtQuick
import QtQuick.Layouts

Window {
    id: auraWindow
    visible: false
    width: Screen.width
    height: Screen.height
    color: "transparent"
    title: "Lirai CursorAuraEffect"

    // ========================================================================
    // 1. Glowing Pulsing ◎ Cursor Aura following AI virtual mouse (Tier 3 libei)
    //    Strictly click-through (empty QRegion mask + WindowTransparentForInput).
    // ========================================================================
    Item {
        id: cursorAuraGroup
        visible: ipcClient.cursorAuraActive
        x: ipcClient.cursorX - width / 2
        y: ipcClient.cursorY - height / 2
        width: 68
        height: 68

        Behavior on x { NumberAnimation { duration: 42; easing.type: Easing.OutCubic } }
        Behavior on y { NumberAnimation { duration: 42; easing.type: Easing.OutCubic } }

        // Outer pulsing glow halo
        Rectangle {
            id: outerHalo
            anchors.centerIn: parent
            width: 58
            height: 58
            radius: 29
            color: Qt.rgba(theme.accent.r, theme.accent.g, theme.accent.b, 0.14)
            border.width: 2
            border.color: theme.accent
            scale: 1.0
            opacity: 0.85

            SequentialAnimation on scale {
                running: ipcClient.cursorAuraActive
                loops: Animation.Infinite
                NumberAnimation { from: 0.90; to: 1.18; duration: 680; easing.type: Easing.InOutSine }
                NumberAnimation { from: 1.18; to: 0.90; duration: 680; easing.type: Easing.InOutSine }
            }

            SequentialAnimation on opacity {
                running: ipcClient.cursorAuraActive
                loops: Animation.Infinite
                NumberAnimation { from: 0.90; to: 0.42; duration: 680; easing.type: Easing.InOutSine }
                NumberAnimation { from: 0.42; to: 0.90; duration: 680; easing.type: Easing.InOutSine }
            }
        }

        // Inner ◎ reticle ring
        Rectangle {
            anchors.centerIn: parent
            width: 24
            height: 24
            radius: 12
            color: "transparent"
            border.width: 2
            border.color: theme.textPrimary
            opacity: 0.92
        }

        // Center ◎ focal dot
        Rectangle {
            anchors.centerIn: parent
            width: 6
            height: 6
            radius: 3
            color: theme.accent
        }

        // Subtle yield hint pill below aura
        Rectangle {
            anchors.top: parent.bottom
            anchors.topMargin: 4
            anchors.horizontalCenter: parent.horizontalCenter
            implicitHeight: 20
            implicitWidth: yieldHintText.implicitWidth + 14
            radius: 6
            color: theme.surfaceGlass
            border.width: 1
            border.color: theme.accent

            Text {
                id: yieldHintText
                anchors.centerIn: parent
                text: "◎ Lirai AI • Gerakkan mouse untuk ambil alih"
                color: theme.textPrimary
                font.pixelSize: 10
                font.weight: Font.Medium
            }
        }
    }

    // ========================================================================
    // 2. Tier 3 Co-Driving Low-Confidence (< 65%) Highlight Box + Question Bubble
    // ========================================================================
    Item {
        id: clarificationLayer
        anchors.fill: parent
        visible: Boolean(ipcClient.clarificationBox.visible)

        readonly property int boxX: Number(ipcClient.clarificationBox.x || 0)
        readonly property int boxY: Number(ipcClient.clarificationBox.y || 0)
        readonly property int boxW: Math.max(48, Number(ipcClient.clarificationBox.width || 180))
        readonly property int boxH: Math.max(32, Number(ipcClient.clarificationBox.height || 52))
        readonly property int confidencePct: Math.round(Number(ipcClient.clarificationBox.confidence || 0.5) * 100)

        // Pulsing target highlight frame around ambiguous UI element
        Rectangle {
            id: targetHighlight
            x: clarificationLayer.boxX
            y: clarificationLayer.boxY
            width: clarificationLayer.boxW
            height: clarificationLayer.boxH
            radius: 10
            color: Qt.rgba(theme.warning.r, theme.warning.g, theme.warning.b, 0.16)
            border.width: 2.5
            border.color: theme.warning

            SequentialAnimation on opacity {
                running: clarificationLayer.visible
                loops: Animation.Infinite
                NumberAnimation { from: 1.0; to: 0.55; duration: 600; easing.type: Easing.InOutSine }
                NumberAnimation { from: 0.55; to: 1.0; duration: 600; easing.type: Easing.InOutSine }
            }
        }

        // Floating clarifying question bubble (auto-clamped inside screen bounds)
        Rectangle {
            id: questionBubble
            width: Math.min(340, Math.max(240, bubbleCol.implicitWidth + 24))
            height: bubbleCol.implicitHeight + 20
            x: Math.max(16, Math.min(auraWindow.width - width - 16, clarificationLayer.boxX))
            y: (clarificationLayer.boxY + clarificationLayer.boxH + height + 20 < auraWindow.height)
                ? (clarificationLayer.boxY + clarificationLayer.boxH + 10)
                : Math.max(48, clarificationLayer.boxY - height - 10)
            radius: Math.max(theme.cornerRadius, 12)
            color: theme.surfaceGlass
            border.width: 1.5
            border.color: theme.warning

            Behavior on color { ColorAnimation { duration: theme.transitionMs } }

            ColumnLayout {
                id: bubbleCol
                anchors.fill: parent
                anchors.margins: 10
                spacing: 5

                RowLayout {
                    Layout.fillWidth: true
                    spacing: 6

                    Rectangle {
                        implicitHeight: 18
                        implicitWidth: confText.implicitWidth + 10
                        radius: 5
                        color: Qt.rgba(theme.warning.r, theme.warning.g, theme.warning.b, 0.25)
                        border.width: 1
                        border.color: theme.warning

                        Text {
                            id: confText
                            anchors.centerIn: parent
                            text: "Co-Driving • Keyakinan " + clarificationLayer.confidencePct + "% (<65%)"
                            color: theme.textPrimary
                            font.pixelSize: 10
                            font.weight: Font.Bold
                        }
                    }
                }

                Text {
                    visible: String(ipcClient.clarificationBox.targetLabel || "").length > 0
                    Layout.fillWidth: true
                    text: "Target: " + String(ipcClient.clarificationBox.targetLabel || "")
                    color: theme.accent
                    font.pixelSize: 11
                    font.weight: Font.DemiBold
                    elide: Text.ElideRight
                }

                Text {
                    Layout.fillWidth: true
                    wrapMode: Text.WordWrap
                    text: String(ipcClient.clarificationBox.question || "Apakah elemen yang disorot ini benar?")
                    color: theme.textPrimary
                    font.pixelSize: 12
                }

                Text {
                    Layout.fillWidth: true
                    text: "Jawab via suara (\"Ya\" / \"Bukan\") atau Super+Space"
                    color: theme.textSecondary
                    font.pixelSize: 10
                }
            }
        }
    }
}
