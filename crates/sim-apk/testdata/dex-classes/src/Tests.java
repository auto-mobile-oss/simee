package t;

import org.junit.runner.RunWith;

class PlainTest {}

@RunWith(org.junit.runners.Parameterized.class)
class ParamTest {}

@RunWith(org.robolectric.RobolectricTestRunner.class)
class DirectTest {}

@RunWith(androidx.test.ext.junit.runners.AndroidJUnit4.class)
class ExtTest {}

@RunWith(org.robolectric.RobolectricTestRunner.class)
abstract class BaseTest {}

class InheritsTest extends BaseTest {}

class MyRunner extends org.robolectric.RobolectricTestRunner {}

@RunWith(MyRunner.class)
class CustomTest {}
