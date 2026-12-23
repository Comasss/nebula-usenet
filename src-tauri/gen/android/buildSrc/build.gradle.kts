plugins {
    `kotlin-dsl`
}

gradlePlugin {
    plugins {
        create("pluginsForCoolKids") {
            id = "rust"
            implementationClass = "RustPlugin"
        }
    }
}

repositories {
    google()
    mavenCentral()
}

dependencies {
    compileOnly(gradleApi())
    implementation("com.android.tools.build:gradle:9.3.1")
    // La versión de Kotlin de toda la app: si no se pone aquí, se usa la que trae el complemento de Android.
    // Tiene que ser la misma que en ../build.gradle.kts.
    implementation("org.jetbrains.kotlin:kotlin-gradle-plugin:2.4.20")
}

