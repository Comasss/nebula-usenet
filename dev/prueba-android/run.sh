#!/usr/bin/env bash
# Arranca el PC (nebula-server), un emulador cuya cámara ve un QR, y lanza prueba.mjs.
set -uo pipefail
mkdir -p out
SDK=${ANDROID_HOME:-$ANDROID_SDK_ROOT}
export PATH="$SDK/platform-tools:$SDK/emulator:$SDK/cmdline-tools/latest/bin:$PATH"
export ANDROID_AVD_HOME="$HOME/.android/avd"; mkdir -p "$ANDROID_AVD_HOME"

echo "::group::KVM"
echo 'KERNEL=="kvm", GROUP="kvm", MODE="0666", OPTIONS+="static_node=kvm"' | sudo tee /etc/udev/rules.d/99-kvm4all.rules >/dev/null
sudo udevadm control --reload-rules; sudo udevadm trigger --name-match=kvm; ls -la /dev/kvm
sudo apt-get update -q >/dev/null; sudo apt-get install -yq ffmpeg librsvg2-bin >/dev/null 2>&1
npm i --no-save --silent ws >/dev/null 2>&1
echo "::endgroup::"

chmod +x server/nebula-server* 2>/dev/null
SRV=$(find server -type f -name 'nebula-server*' | head -1)
(exec "$SRV" --data-dir "$PWD/out/pc" --port 5090 --bind 0.0.0.0 --download-dir "$PWD/out/pc/dl" > out/pc.log 2>&1) &
sleep 3
node dev/prueba-android/preparar.mjs || exit 1

echo "::group::Imagen"
sdkmanager --list 2>/dev/null | grep -oE 'system-images;android-[0-9.]+[^ ]*;[a-z0-9_]+;x86_64' | sort -uV > out/imagenes.txt
grep -E 'android-37' out/imagenes.txt
IMG=$(grep -E "^system-images;android-${API}(\.0)?;${TARGET};x86_64$" out/imagenes.txt | head -1)
echo "Imagen: $IMG"
yes 2>/dev/null | sdkmanager --install "$IMG" emulator platform-tools 2>&1 | grep -v '%' | tail -3
echo no | avdmanager create avd -n t -k "$IMG" --device pixel_6 --force 2>&1 | tail -1
emulator -list-avds; emulator -help-camera-back | tee out/ayuda-camara.txt; emulator -help 2>&1 | grep -iE 'camera|scene' | tee -a out/ayuda-camara.txt
echo "::endgroup::"

CAM=(-camera-back emulated)
if grep -qi 'imagefile' out/ayuda-camara.txt; then CAM=(-camera-back "imagefile:$PWD/out/camara.png")
elif grep -qi 'videofile' out/ayuda-camara.txt; then
  ffmpeg -loglevel error -y -loop 1 -i out/camara.png -t 5 -r 15 -pix_fmt yuv420p out/camara.mp4; CAM=(-camera-back "videofile:$PWD/out/camara.mp4")
elif grep -qi 'virtualscene-poster' out/ayuda-camara.txt; then CAM=(-camera-back virtualscene -virtualscene-poster "wall=$PWD/out/qr.png" -virtualscene-poster "table=$PWD/out/qr.png"); fi
echo "Cámara: ${CAM[*]}" | tee out/camara.txt
(exec emulator -avd t -no-window -no-audio -no-boot-anim -no-snapshot -gpu swiftshader_indirect "${CAM[@]}" -camera-front none -memory 4096 > out/emulador.log 2>&1) &
timeout 240 adb wait-for-device || { cat out/emulador.log; exit 1; }
for i in $(seq 1 180); do [ "$(adb shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ] && break; sleep 2; done
echo "Android $(adb shell getprop ro.build.version.release), API $(adb shell getprop ro.build.version.sdk), $(adb shell getprop ro.product.cpu.abilist), arrancado en $((i * 2)) s" | tee out/version.txt
sleep 20
adb shell settings put global window_animation_scale 0; adb shell settings put global transition_animation_scale 0; adb shell settings put global animator_duration_scale 0
adb shell svc power stayon true; adb shell input keyevent 82
adb shell ip -4 addr | grep inet
timeout 900 node dev/prueba-android/prueba.mjs; code=$?
if adb shell getprop ro.product.cpu.abilist | grep -q arm64; then
  echo "=== El APK oficial (arm64): de la 1.13.0 a la nueva"
  timeout 2000 node dev/prueba-android/oficial.mjs || code=1
fi
timeout 60 adb logcat -d > out/logcat.txt 2>/dev/null
echo "::group::Fallos en el registro de Android"; grep -E 'FATAL EXCEPTION|AndroidRuntime|Fatal signal' out/logcat.txt | head -20; echo "::endgroup::"
tail -5 out/emulador.log
rm -rf out/pc/dl
exit $code
