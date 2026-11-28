import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

Window {
    id: voiceWindow
    visible: false
    width: 556
    height: ipcClient.textInputActive ? 132 : 88
    color: "transparent"
    title: "Lirai VoiceIntentBar"

    property int wavePhase: 0

    Timer {
        interval: 90
        running: ipcClient.voiceState === "listening"
            || ipcClient.voiceState === "speaking"
            || ipcClient.voiceState === "barge_in"
        repeat: true
        onTriggered: voiceWindow.wavePhase = (voiceWindow.wavePhase + 1) % 360
    }

    Connections {
        target: ipcClient
        function onFocusTextIntentRequested() {
            intentInput.forceActiveFocus()
            intentInput.selectAll()
        }
    }

    function voiceBadgeLabel() {
        switch (ipcClient.voiceState) {
        case "listening":
            return "Suara: Mendengar | Barge-In"
        case "barge_in":
            return "Suara: Barge-In (<30ms)"
        case "speaking":
            return "Suara: Bicara | Barge-In"
        case "thinking":
            return "Suara: Analisis (/think)"
        case "mic_offline":
            return "Mikrofon Terputus — Mode Ketik"
        case "disabled":
            return "Suara: Nonaktif (Pure OS)"
        default:
            return "Suara: Aktif | Barge-In"
        }
    }

    function voiceAccentColor() {
        if (ipcClient.voiceState === "mic_offline") {
            return theme.warning
        }
        if (ipcClient.voiceState === "barge_in") {
            return theme.danger
        }
        if (ipcClient.voiceState === "listening" || ipcClient.voiceState === "speaking") {
            return theme.accent
        }
        return theme.success
    }

    function barLevel(idx) {
        var levels = ipcClient.audioLevels
        var baseVal = (levels && idx < levels.length) ? Number(levels[idx]) : 0.2
        if (ipcClient.voiceState === "listening" || ipcClient.voiceState === "speaking" || ipcClient.voiceState === "barge_in") {
            var pulse = 0.22 * Math.sin((voiceWindow.wavePhase * 0.22) + idx * 1.1)
            return Math.max(0.14, Math.min(1.0, baseVal + pulse))
        }
        return Math.max(0.12, Math.min(0.45, baseVal))
    }

    Rectangle {
        id: pillFrame
        anchors.fill: parent
        radius: Math.max(theme.cornerRadius, 16)
        color: theme.surfaceGlass
        border.width: 1
        border.color: (ipcClient.voiceState === "listening" || ipcClient.textInputActive)
            ? theme.accent
            : theme.border

        Behavior on color { ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic } }
        Behavior on border.color { ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic } }

        ColumnLayout {
            anchors.fill: parent
            anchors.margins: 12
            spacing: 8

            // Row 1: Mic glyph + animated real-time waveform + streaming transcript + keyboard toggle
            RowLayout {
                Layout.fillWidth: true
                spacing: 10

                Text {
                    text: "🎙"
                    font.pixelSize: 16
                    color: voiceWindow.voiceAccentColor()
                }

                // Real-time animated waveform bars (▁▃▇▅▂▁ visual equivalent)
                Row {
                    id: waveformBars
                    spacing: 3
                    Layout.alignment: Qt.AlignVCenter

                    Repeater {
                        model: 6

                        delegate: Rectangle {
                            required property int index
                            width: 4
                            height: Math.round(6 + voiceWindow.barLevel(index) * 18)
                            radius: 2
                            anchors.verticalCenter: parent.verticalCenter
                            color: voiceWindow.voiceAccentColor()

                            Behavior on height {
                                NumberAnimation { duration: 75; easing.type: Easing.OutQuad }
                            }
                            Behavior on color {
                                ColorAnimation { duration: theme.transitionMs }
                            }
                        }
                    }
                }

                // Streaming STT transcript
                Text {
                    Layout.fillWidth: true
                    elide: Text.ElideRight
                    text: ipcClient.voiceTranscript.length > 0
                        ? ("\"" + ipcClient.voiceTranscript + "\"")
                        : "Katakan \"Hey Lirai\" atau tekan Super+Space..."
                    color: ipcClient.voiceTranscript.length > 0 ? theme.textPrimary : theme.textSecondary
                    font.pixelSize: 13
                    font.weight: ipcClient.voiceTranscript.length > 0 ? Font.Medium : Font.Normal
                    Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                }

                // Super+Space text fallback toggle button
                Rectangle {
                    implicitHeight: 26
                    implicitWidth: kbdToggleText.implicitWidth + 14
                    radius: 7
                    color: kbdMouse.containsMouse || ipcClient.textInputActive ? theme.accentSoft : "transparent"
                    border.width: 1
                    border.color: ipcClient.textInputActive ? theme.accent : theme.border

                    Text {
                        id: kbdToggleText
                        anchors.centerIn: parent
                        text: "Super+Space"
                        color: theme.textPrimary
                        font.pixelSize: 10
                        font.family: "JetBrains Mono, monospace"
                    }

                    MouseArea {
                        id: kbdMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: ipcClient.toggleTextIntentBar()
                    }
                }
            }

            // Row 2: [Suara: Aktif | Barge-In] & [Tier 3: Siaga] status badges
            RowLayout {
                Layout.fillWidth: true
                spacing: 8

                Rectangle {
                    implicitHeight: 22
                    implicitWidth: voiceBadgeText.implicitWidth + 14
                    radius: 6
                    color: Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.45)
                    border.width: 1
                    border.color: voiceWindow.voiceAccentColor()

                    Text {
                        id: voiceBadgeText
                        anchors.centerIn: parent
                        text: "[" + voiceWindow.voiceBadgeLabel() + "]"
                        color: theme.textPrimary
                        font.pixelSize: 11
                        font.weight: Font.Medium
                    }
                }

                Rectangle {
                    implicitHeight: 22
                    implicitWidth: tier3BadgeText.implicitWidth + 14
                    radius: 6
                    color: Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.45)
                    border.width: 1
                    border.color: ipcClient.tier3State === "Aktif"
                        ? theme.accent
                        : (ipcClient.tier3State === "Yield" ? theme.warning : theme.border)

                    Text {
                        id: tier3BadgeText
                        anchors.centerIn: parent
                        text: "[Tier 3: " + ipcClient.tier3State + "]"
                        color: theme.textPrimary
                        font.pixelSize: 11
                        font.weight: Font.Medium
                    }
                }

                Item { Layout.fillWidth: true }

                Text {
                    text: "WCAG " + theme.wcagRatio.toFixed(1) + ":1"
                    color: theme.textSecondary
                    font.pixelSize: 10
                    font.family: "JetBrains Mono, monospace"
                }
            }

            // Row 3: Super+Space text intent fallback input
            RowLayout {
                visible: ipcClient.textInputActive
                Layout.fillWidth: true
                spacing: 8

                TextField {
                    id: intentInput
                    Layout.fillWidth: true
                    implicitHeight: 34
                    placeholderText: "Ketik perintah untuk Lirai (Enter kirim, Esc tutup)..."
                    placeholderTextColor: theme.textSecondary
                    color: theme.textPrimary
                    font.pixelSize: 13
                    selectByMouse: true

                    background: Rectangle {
                        radius: 8
                        color: Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.7)
                        border.width: 1
                        border.color: intentInput.activeFocus ? theme.accent : theme.border
                    }

                    Keys.onReturnPressed: {
                        if (intentInput.text.trim().length > 0) {
                            ipcClient.submitTextIntent(intentInput.text)
                            intentInput.text = ""
                        }
                    }
                    Keys.onEnterPressed: {
                        if (intentInput.text.trim().length > 0) {
                            ipcClient.submitTextIntent(intentInput.text)
                            intentInput.text = ""
                        }
                    }
                    Keys.onEscapePressed: {
                        ipcClient.textInputActive = false
                    }
                }

                Rectangle {
                    implicitHeight: 34
                    implicitWidth: 68
                    radius: 8
                    color: sendMouse.containsMouse ? theme.accent : theme.accentSoft
                    border.width: 1
                    border.color: theme.accent

                    Text {
                        anchors.centerIn: parent
                        text: "Kirim"
                        color: theme.textPrimary
                        font.pixelSize: 12
                        font.weight: Font.DemiBold
                    }

                    MouseArea {
                        id: sendMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: {
                            if (intentInput.text.trim().length > 0) {
                                ipcClient.submitTextIntent(intentInput.text)
                                intentInput.text = ""
                            }
                        }
                    }
                }
            }
        }
    }
}
