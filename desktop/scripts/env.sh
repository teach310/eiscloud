# ほかの scripts/ から読む。シェルの設定も xcode-select も変えず、ここだけで効かせる
export PATH="$HOME/.cargo/bin:$PATH"
export DEVELOPER_DIR=/Library/Developer/CommandLineTools
export CARGO_BUILD_JOBS=4
desktop="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
trial="$HOME/eisdrive-trial"
