import os
import sys
import subprocess
import platform
import venv

def detect_environment():
    os_name = platform.system().lower()
    arch = platform.machine().lower()
    
    print(f"Detected Operating System: {os_name}")
    print(f"Detected Architecture: {arch}")
    
    # We can add specific logic here if certain architectures need different packages.
    # For now, pandas, scikit-learn, onnx, skl2onnx, and ta are well-supported on Mac M-Series (arm64), Linux, and Windows.
    # If a GPU was available (e.g. CUDA on Linux), we could append torch or specific XGBoost wheels here.
    return os_name, arch

def create_venv(venv_dir="venv"):
    if not os.path.exists(venv_dir):
        print(f"Creating virtual environment in '{venv_dir}'...")
        venv.create(venv_dir, with_pip=True)
    else:
        print(f"Virtual environment '{venv_dir}' already exists.")
        
def get_pip_path(venv_dir="venv"):
    if platform.system().lower() == "windows":
        return os.path.join(venv_dir, "Scripts", "pip.exe")
    else:
        return os.path.join(venv_dir, "bin", "pip")

def install_dependencies(pip_path, os_name, arch):
    packages = [
        "pandas",
        "scikit-learn",
        "joblib",
        "ta",
        "onnx",
        "skl2onnx",
        "onnxruntime" # Included for verifying ONNX export locally if needed
    ]
    
    print("Installing dependencies...")
    subprocess.check_call([pip_path, "install", "--upgrade", "pip"])
    subprocess.check_call([pip_path, "install"] + packages)
    print("Dependencies installed successfully.")

if __name__ == "__main__":
    print("--- Environment Setup ---")
    os_name, arch = detect_environment()
    
    venv_dir = os.path.join(os.path.dirname(os.path.abspath(__file__)), "venv")
    create_venv(venv_dir)
    
    pip_path = get_pip_path(venv_dir)
    install_dependencies(pip_path, os_name, arch)
    
    print("\nSetup complete! You can activate the environment with:")
    if os_name == "windows":
        print(f"    {os.path.join('venv', 'Scripts', 'activate')}")
    else:
        print(f"    source {os.path.join('venv', 'bin', 'activate')}")
