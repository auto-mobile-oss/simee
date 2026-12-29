//! What java_gl.rs reads in a name and a signature; `apps/simee/tests/e2e_host_app.rs` calls the natives.

use super::super::java_gl::{Answer, Argument, Handle, needed, plain, read};

const N: Argument = Argument::Number;

#[test]
fn a_signature_says_what_the_arguments_are() {
    let array = |size| Argument::Array { size, from: true };
    assert_eq!(read("(IF[FI)V", true), Some((vec![N, Argument::Real, array(4)], Answer::Nothing)));
    // The last number is not where the array before it starts.
    assert_eq!(read("(I[III)Z", true), Some((vec![N, array(4), N], Answer::Truth)));
    assert_eq!(read("(IIZLjava/nio/FloatBuffer;)V", true), Some((vec![N, N, N, Argument::Buffer], Answer::Nothing)));
    assert_eq!(read("(I[Ljava/lang/String;[JI)V", true), Some((vec![N, Argument::Texts, array(8)], Answer::Nothing)));
    assert_eq!(read("(I)Ljava/lang/String;", true), Some((vec![N], Answer::Text)));
    let handle = Argument::Handle(Handle::New);
    let context = "(Landroid/opengl/EGLDisplay;Landroid/opengl/EGLConfig;Landroid/opengl/EGLContext;[II)Landroid/opengl/EGLContext;";
    assert_eq!(read(context, true), Some((vec![handle, handle, handle, array(4)], Answer::Made(c"EGLContext"))));
    // EGL 1.0's arrays have no offset.
    let first = "(Ljavax/microedition/khronos/egl/EGLDisplay;Ljavax/microedition/khronos/egl/EGLSurface;I[I)Z";
    let whole = Argument::Array { size: 4, from: false };
    assert_eq!(
        read(first, false),
        Some((vec![Argument::Handle(Handle::Display), Argument::Handle(Handle::Surface), N, whole], Answer::Truth))
    );
}

#[test]
fn what_is_not_known_is_not_handed_over() {
    for odd in [
        "(IB)V",
        "(D)V",
        "(Landroid/opengl/GLES32$DebugProc;)V",
        "(I)[Ljava/lang/String;",
        "(I",
        "I)V",
        "(Ljava/lang/String)V",
        "([)V",
        "(é)V",
    ] {
        assert_eq!(read(odd, true), None, "{odd}");
    }
}

#[test]
fn a_name_loses_what_only_java_has() {
    assert_eq!(plain("glClear"), ("glClear", false));
    assert_eq!(plain("glVertexAttribPointerBounds"), ("glVertexAttribPointer", true));
    assert_eq!(plain("_eglCreateContext"), ("eglCreateContext", false));
}

#[test]
fn how_much_an_array_has_to_have() {
    let all = [
        ("glUniform3fv", &[1, 2][..], 6),
        ("glUniform4uiv", &[1, 2], 8),
        ("glUniformMatrix4fv", &[1, 2, 0], 32),
        ("glUniformMatrix2x3fv", &[1, 1, 0], 6),
        ("glProgramUniform2iv", &[9, 1, 3], 6),
        ("glProgramUniformMatrix3x4fv", &[9, 1, 2, 0], 24),
        ("glVertexAttrib4fv", &[1], 4),
        ("glVertexAttribI4iv", &[1], 4),
        ("glGenTextures", &[5], 5),
        ("glDeleteBuffers", &[0], 0),
        ("glDrawBuffers", &[2], 2),
        ("glGetIntegerv", &[7], 1),
        ("glGenerateMipmap", &[7], 1),
        ("glUniformBlockBinding", &[7, 8], 1),
        // OpenGL says that it is wrong.
        ("glDeleteBuffers", &[-1], 0),
    ];
    for (name, numbers, wanted) in all {
        assert_eq!(needed(name, numbers), wanted, "{name}");
    }
}
